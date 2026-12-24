//! Provisional model output and its incremental layout.

use super::App;
use crate::{
    display::safe_text_owned,
    live::{Live, LiveKind, LiveTool},
    transcript::{
        Cell, LIVE_LINE_LEAD, RenderedContent, Thinking, View, more_reasoning_rows,
        reasoning_rows_indented, streaming_thought_row, streaming_thought_time, thought_shows_time,
    },
    transport::{Stream, Thought},
    wrap::RowCopy,
};
use std::{ops::Range, time::Instant};

/// Confirmed expansions waiting for their commit; streams rarely run more
/// than a step or two ahead of the SDK, so overflow is a documented
/// best-effort loss (the oldest stays collapsed), never a misattribution.
const PENDING_EXPANSIONS: usize = 32;

/// Reasoning commits remembered for a late confirmation.
const RECENT_COMMITS: usize = 16;

/// Where the last line of a thought shown in full starts, and the rows above
/// it, of the `head` rows the thought takes. Zero while it has one line.
fn stable_thought(reasoning: &str, width: usize, indent: usize, head: usize) -> (usize, usize) {
    let text = reasoning.trim_end();
    match text.rfind('\n') {
        Some(end) if !text[..end].trim().is_empty() => {
            let last = more_reasoning_rows(&text[end + 1..], width, indent);
            (end + 1, head - last.lines.len())
        }
        _ => (0, 0),
    }
}

/// The rows a streaming thought draws of its own.
fn thought_rows(
    live: &mut Live,
    width: usize,
    thinking: Thinking,
    expanded: bool,
    placement: LiveThoughtPlacement,
    now: Instant,
) -> RenderedContent {
    let indent = match placement {
        LiveThoughtPlacement::Absorbed => return RenderedContent::default(),
        LiveThoughtPlacement::InRun => 2,
        LiveThoughtPlacement::Standalone => 0,
    };
    if thinking == Thinking::Collapsed && !expanded {
        let room = width.saturating_sub(indent + 2);
        let (time, room) = streaming_thought_time(live.thinking().elapsed(now), room);
        return streaming_thought_row(&time, live.thought_row(room), width, indent);
    }
    reasoning_rows_indented(&live.reasoning, width, thinking, expanded, indent)
}

/// The commit whose updates are being applied (`Stream::Commit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Committing {
    pub(super) seq: u64,
    /// Its thoughts open expanded (their stream was expanded and confirmed).
    pub(super) expanded: bool,
}

/// Where a streaming thought sits relative to the committed transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveThoughtPlacement {
    /// Before a run exists: after a blank spacer, at the root indent.
    Standalone,
    /// Inside the active tail run, matching the committed thought's rows.
    InRun,
    /// Folded into the run's live line, drawing no rows of its own.
    Absorbed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LiveLayoutKey {
    width: usize,
    thinking: Thinking,
    expanded: bool,
    placement: LiveThoughtPlacement,
    theme: usize,
}

/// Layout of the live reply in `App::live_rows`, extended in place as the
/// reply streams.
///
/// `live_rows` holds a spacer and the reasoning rows (`head` rows, none
/// without reasoning, of which a delta redoes only the last line's), then a spacer and the Markdown rows of the text (none
/// while the text is blank). The first `stable_len` bytes of the text were
/// rendered as the first `stable_rows` Markdown rows, which later text cannot
/// change, so each delta renders only the rest. A width, view or theme change
/// starts over, as does text that defines link references, which is then
/// rendered whole every time.
pub(super) struct LiveLayout {
    /// Width, reasoning setting, streaming thought expanded, placement, theme.
    pub(super) key: LiveLayoutKey,
    pub(super) laid_out: bool,
    pub(super) reasoning_len: usize,
    /// Whole seconds of thinking a collapsed thought shows.
    seconds: u64,
    pub(super) text_len: usize,
    pub(super) head: usize,
    /// Bytes of a thought shown in full before its last line, and the head
    /// rows they take: later deltas cannot change those.
    thought_stable: (usize, usize),
    pub(super) stable_len: usize,
    pub(super) stable_rows: usize,
    pub(super) after: Option<crate::markdown::After>,
    pub(super) whole: bool,
    /// The rest rendered no rows, so the caret is on the last stable row.
    pub(super) caret_on_stable: bool,
}

impl LiveLayout {
    pub(super) fn new(key: LiveLayoutKey) -> Self {
        Self {
            key,
            laid_out: false,
            reasoning_len: 0,
            seconds: 0,
            text_len: 0,
            head: 0,
            thought_stable: (0, 0),
            stable_len: 0,
            stable_rows: 0,
            after: None,
            whole: false,
            caret_on_stable: false,
        }
    }

    #[cfg(test)]
    pub(super) fn thought_continues(&self) -> bool {
        self.thought_stable.0 > 0
    }
}

impl Live {
    /// The live rows rendered from scratch: the reference `layout_live` must
    /// match exactly.
    #[cfg(test)]
    pub(super) fn render(
        &mut self,
        width: usize,
        view: View,
        expanded: bool,
        placement: LiveThoughtPlacement,
        now: Instant,
    ) -> RenderedContent {
        use ratatui::text::{Line, Span};
        let t = crate::theme::get();
        let mut content = RenderedContent::default();
        self.forget_thought_row();
        let reasoning = thought_rows(self, width, view.thinking, expanded, placement, now);
        if !reasoning.lines.is_empty() {
            let spacer = usize::from(placement == LiveThoughtPlacement::Standalone);
            if spacer > 0 {
                content.lines.push(Line::default());
                content.copy.push(RowCopy::default());
            }
            content.targets = reasoning
                .targets
                .into_iter()
                .map(|hit| crate::transcript::Hit {
                    row: hit.row + spacer,
                    ..hit
                })
                .collect();
            content.lines.extend(reasoning.lines);
            content.copy.extend(reasoning.copy);
        }
        if !self.text.trim().is_empty() {
            content.lines.push(Line::default());
            content.copy.push(RowCopy::default());
            let (mut text, copy) = crate::markdown::render_with_copy(
                &self.text,
                width,
                &[Span::styled("● ", t.accent())],
                &[Span::raw("  ")],
            );
            if let Some(last) = text.last_mut() {
                // The streaming caret is presentation only, not copy text.
                last.spans.push(Span::styled("▍", t.accent()));
            }
            content.lines.extend(text);
            content.copy.extend(copy);
        }
        content
    }
}

impl App {
    /// The call whose arguments stream, while they are the latest output.
    pub(crate) fn preparing(&self) -> Option<&LiveTool> {
        self.live
            .as_ref()
            .filter(|live| live.latest == Some(LiveKind::Tool))
            .and_then(|live| live.tool.as_ref())
    }

    /// Refresh the single provisional row cache only when presenting the
    /// current transcript, never while a selection owns the last layout.
    pub fn layout_live(&mut self, width: usize, view: View, now: Instant) {
        use ratatui::text::{Line, Span};
        // The preparing row follows every other provisional row. Take it off
        // first, so the incremental layout below only sees its own rows.
        let tail = std::mem::take(&mut self.live_tail);
        let keep = self.live_rows.lines.len().saturating_sub(tail);
        self.live_rows.lines.truncate(keep);
        self.live_rows.copy.truncate(keep);
        self.live_rows.pulses.clear();
        self.transcript.set_now(now);
        self.layout_live_rows(width, view, now);
        // Streaming call arguments are shown by size only: as the active
        // run's live line, or, before the turn has a run or below other
        // provisional rows, as a row at the tail. Without a run, the run's
        // summary takes its place when the call commits, so its dot sits
        // where the summary's dot will be.
        let Some(status) = self.preparing().map(LiveTool::status) else {
            self.transcript.set_preparing(None);
            return;
        };
        let icon = self
            .preparing()
            .and_then(|tool| tool.name.as_deref())
            .map_or("●", crate::transcript::run_icon);
        let in_run = self.transcript.tail_run_open(view).is_some();
        if in_run && self.live_rows.lines.is_empty() {
            self.transcript.set_preparing(Some(status));
            return;
        }
        self.transcript.set_preparing(None);
        let t = crate::theme::get();
        let replying = self
            .live
            .as_ref()
            .is_some_and(|live| !live.text.trim().is_empty());
        let rows = &mut self.live_rows;
        if in_run && !replying {
            // Below a thought in the run, where the run's live line would be.
            rows.lines.push(Line::from(Span::styled(
                crate::transcript::truncate(&format!("  ⎿ {status}"), width),
                t.muted(),
            )));
            rows.copy.push(RowCopy::hidden());
            self.live_tail = 1;
            return;
        }
        rows.lines.push(Line::default());
        rows.copy.push(RowCopy::default());
        rows.pulses.push(crate::transcript::Pulse {
            row: rows.lines.len(),
            span: 0,
        });
        rows.lines.push(Line::from(vec![
            Span::styled(format!("{icon} "), t.subdued()),
            Span::styled(
                crate::transcript::truncate(&status, width.saturating_sub(2).max(1)),
                t.muted(),
            ),
        ]));
        rows.copy.push(RowCopy::hidden());
        self.live_tail = 2;
    }

    /// When a time shown for running work changes next, with the `page` rows
    /// in view and the provisional ones after `committed`. As for every other
    /// animation, none does behind a dialog or while the user decides.
    pub(crate) fn next_second(
        &self,
        now: Instant,
        width: usize,
        committed: usize,
        page: Range<usize>,
    ) -> Option<Instant> {
        if self.modal.is_some() || !self.interactions.is_empty() {
            return None;
        }
        // The active run's live line ends the committed rows.
        let live_line = committed.saturating_sub(1);
        let expanded = self.live_thought_expanded;
        let thinking = self
            .live
            .as_ref()
            .filter(|live| {
                let placement = self.live_thought_placement(self.transcript_view(), expanded);
                let (row, lead) = match placement {
                    LiveThoughtPlacement::Absorbed => (live_line, LIVE_LINE_LEAD),
                    LiveThoughtPlacement::InRun => (committed, 4),
                    LiveThoughtPlacement::Standalone => (committed + 1, 2),
                };
                self.thinking == Thinking::Collapsed
                    && !expanded
                    && !live.reasoning.trim().is_empty()
                    && thought_shows_time(width.saturating_sub(lead))
                    && page.contains(&row)
            })
            .and_then(|live| live.thinking().next_second(now));
        let running = self
            .transcript
            .next_second(now)
            .filter(|_| page.contains(&live_line));
        [thinking, running].into_iter().flatten().min()
    }

    /// Stops the time of calls that wait for the user's approval.
    pub(super) fn hold_waiting_calls(&mut self, now: Instant) {
        if self.interactions.is_empty() && self.held_calls.is_empty() {
            return;
        }
        let waiting: Vec<String> = self
            .interactions
            .iter()
            .filter_map(|interaction| interaction.approval_call().map(str::to_owned))
            .collect();
        for call in &self.held_calls {
            if !waiting.contains(call) {
                self.transcript.hold_call(call, false, now);
            }
        }
        for call in &waiting {
            self.transcript.hold_call(call, true, now);
        }
        self.held_calls = waiting;
    }

    /// How a streaming thought should be laid out relative to the committed
    /// transcript under `view`. A thought joining a folded run under the
    /// default collapsed setting is absorbed into the run's hint; one that
    /// would commit as visible rows (an open run, an expanded thought, or
    /// `/thinking full`) renders in place at the run member's indent so its
    /// commit does not move it.
    pub(super) fn live_thought_placement(
        &self,
        view: View,
        expanded: bool,
    ) -> LiveThoughtPlacement {
        match self.transcript.tail_run_open(view) {
            Some(open) if view.thinking == Thinking::Collapsed && !expanded && !open => {
                LiveThoughtPlacement::Absorbed
            }
            Some(_) if view.thinking != Thinking::Hidden => LiveThoughtPlacement::InRun,
            _ => LiveThoughtPlacement::Standalone,
        }
    }

    fn layout_live_rows(&mut self, width: usize, view: View, now: Instant) {
        use ratatui::text::{Line, Span};
        let expanded = self.live_thought_expanded;
        let placement = self.live_thought_placement(view, expanded);
        let Some(live) = &mut self.live else {
            self.live_rows = RenderedContent::default();
            self.live_layout = None;
            self.transcript.set_streaming_thought(None);
            self.transcript.set_thought_in_place(false);
            return;
        };
        self.live_rows_epoch = self.live_epoch;
        // A thought streaming into a live run is either its live line or
        // rows of its own, never both, and its commit keeps that choice.
        let thought = !live.reasoning.trim().is_empty();
        let streaming = (thought && placement == LiveThoughtPlacement::Absorbed).then(|| {
            let room = width.saturating_sub(LIVE_LINE_LEAD);
            let (time, room) = streaming_thought_time(live.thinking().elapsed(now), room);
            time + live.thought_row(room)
        });
        self.transcript.set_streaming_thought(streaming);
        self.transcript
            .set_thought_in_place(thought && placement == LiveThoughtPlacement::InRun);
        let thinking = match placement {
            LiveThoughtPlacement::Absorbed => Thinking::Hidden,
            _ => view.thinking,
        };
        let key = LiveLayoutKey {
            width,
            thinking,
            expanded,
            placement,
            theme: crate::theme::generation(),
        };
        let layout = match &mut self.live_layout {
            Some(layout) if layout.key == key => layout,
            slot => {
                if slot.is_none() {
                    self.live_source = self.live_source.wrapping_add(1);
                }
                self.live_rows = RenderedContent::default();
                slot.insert(LiveLayout::new(key))
            }
        };
        let rows = &mut self.live_rows;
        let seconds = live.thinking().elapsed(now).as_secs();
        let ticked = thinking == Thinking::Collapsed && !expanded && layout.seconds != seconds;
        layout.seconds = seconds;
        let indent = if placement == LiveThoughtPlacement::InRun {
            2
        } else {
            0
        };
        if layout.thought_stable.0 > 0 && layout.reasoning_len != live.reasoning.len() {
            // Only the last line of a thought shown in full can still grow.
            let (from, keep) = layout.thought_stable;
            let more = more_reasoning_rows(live.reasoning[from..].trim_end(), width, indent);
            let head = keep + more.lines.len();
            rows.lines.splice(keep..layout.head, more.lines);
            rows.copy.splice(keep..layout.head, more.copy);
            layout.head = head;
            layout.reasoning_len = live.reasoning.len();
            layout.thought_stable = stable_thought(&live.reasoning, width, indent, head);
        } else if !layout.laid_out || ticked || layout.reasoning_len != live.reasoning.len() {
            let reasoning = thought_rows(live, width, thinking, expanded, placement, now);
            let spacer = usize::from(
                placement == LiveThoughtPlacement::Standalone && !reasoning.lines.is_empty(),
            );
            if reasoning.lines.is_empty() {
                rows.targets.clear();
            } else {
                rows.targets = reasoning
                    .targets
                    .iter()
                    .map(|hit| crate::transcript::Hit {
                        row: hit.row + spacer,
                        ..*hit
                    })
                    .collect();
            }
            let head = if reasoning.lines.is_empty() {
                0
            } else {
                reasoning.lines.len() + spacer
            };
            let spacer_line = (spacer > 0).then(Line::default);
            rows.lines.splice(
                0..layout.head,
                spacer_line.into_iter().chain(reasoning.lines),
            );
            let spacer_copy = (spacer > 0).then(RowCopy::default);
            rows.copy.splice(
                0..layout.head,
                spacer_copy.into_iter().chain(reasoning.copy),
            );
            layout.head = head;
            layout.reasoning_len = live.reasoning.len();
            if head > 0 && (thinking == Thinking::Full || expanded) {
                layout.thought_stable = stable_thought(&live.reasoning, width, indent, head);
            }
        }
        if layout.laid_out && layout.text_len == live.text.len() {
            return;
        }
        layout.laid_out = true;
        layout.text_len = live.text.len();
        let t = crate::theme::get();
        let first = [Span::styled("● ", t.accent())];
        let rest = [Span::raw("  ")];
        if std::mem::take(&mut layout.caret_on_stable) {
            rows.lines[layout.head + layout.stable_rows].spans.pop();
        }
        // Keep the spacer and the stable rows; render the rest of the text.
        let keep = if layout.stable_len > 0 {
            layout.head + 1 + layout.stable_rows
        } else {
            layout.head
        };
        rows.lines.truncate(keep);
        rows.copy.truncate(keep);
        if live.text.trim().is_empty() {
            return;
        }
        if layout.stable_len == 0 {
            rows.lines.push(Line::default());
            rows.copy.push(RowCopy::default());
        }
        let continued = crate::markdown::render_continued(
            &live.text[layout.stable_len..],
            width,
            &first,
            &rest,
            layout.after.clone(),
            &mut rows.lines,
            &mut rows.copy,
        );
        if continued.restart {
            // An unsupported or inconsistent fence tail: rebuild the whole
            // live reply once, as the definition fallback does.
            rows.lines.truncate(layout.head + 1);
            rows.copy.truncate(layout.head + 1);
            let full = crate::markdown::render_continued(
                &live.text,
                width,
                &first,
                &rest,
                None,
                &mut rows.lines,
                &mut rows.copy,
            );
            layout.stable_len = 0;
            layout.stable_rows = 0;
            layout.after = None;
            layout.whole = full.definitions;
            if !full.definitions
                && let Some(resume) = full.resume
            {
                layout.stable_len = resume.offset;
                layout.stable_rows = resume.rows;
                layout.after = Some(resume.after);
            }
        } else if continued.definitions {
            // Definitions can change rows anywhere: render the text whole.
            if layout.stable_len > 0 {
                rows.lines.truncate(layout.head + 1);
                rows.copy.truncate(layout.head + 1);
                crate::markdown::render_continued(
                    &live.text,
                    width,
                    &first,
                    &rest,
                    None,
                    &mut rows.lines,
                    &mut rows.copy,
                );
            }
            layout.whole = true;
            layout.stable_len = 0;
            layout.stable_rows = 0;
            layout.after = None;
        } else if !layout.whole
            && let Some(resume) = continued.resume
        {
            layout.stable_len += resume.offset;
            layout.stable_rows += resume.rows;
            layout.after = Some(resume.after);
        }
        // The streaming caret is presentation only, not copy text.
        let last = rows.lines.len() - 1;
        rows.lines[last].spans.push(Span::styled("▍", t.accent()));
        layout.caret_on_stable = last <= layout.head + layout.stable_rows;
    }

    /// Ends the provisional stream. An expanded thought whose commit the
    /// bridge confirmed waits for that commit; one not yet confirmed may be
    /// claimed by a late confirmation of the commit that retired it.
    pub(super) fn clear_live(&mut self) {
        let expanded = std::mem::take(&mut self.live_thought_expanded) && self.live.is_some();
        match (expanded, self.live_owner.take()) {
            (true, Some(seq)) => self.expect_expanded(seq),
            (true, None) => self.retired_expanded = true,
            _ => {}
        }
        self.committing = None;
        self.live = None;
        self.live_layout = None;
    }

    /// A confirmed, expanded commit that has not arrived yet. Overflow
    /// (more than `PENDING_EXPANSIONS` streams ahead of the SDK at once)
    /// forgets the oldest: best-effort presentation, never a wrong thought.
    fn expect_expanded(&mut self, seq: u64) {
        if self.expanded_commits.len() == PENDING_EXPANSIONS {
            self.expanded_commits.pop_front();
        }
        self.expanded_commits.push_back(seq);
    }

    /// A late confirmation for `seq`, after the SDK event retired the
    /// preview: expand the thoughts that commit pushed, or wait for it.
    pub(super) fn claim_retired(&mut self, seq: u64) {
        if let Some((_, thoughts)) = self
            .recent_commits
            .iter()
            .find(|(commit, _)| *commit == seq)
        {
            for id in thoughts.clone() {
                self.transcript.expand(id);
            }
        } else if self
            .recent_commits
            .back()
            .is_none_or(|(latest, _)| seq > *latest)
        {
            self.expect_expanded(seq);
        }
        // Otherwise the SDK passed it without reasoning: nothing to expand.
    }

    /// Drops expansion state that belongs to the previous session.
    pub(super) fn forget_stream_expansion(&mut self) {
        self.expanded_commits.clear();
        self.retired_expanded = false;
        self.recent_commits.clear();
        self.committing = None;
    }

    pub(super) fn reasoning_committed(&mut self, mut thought: Thought) {
        if !thought.text.trim().is_empty() {
            thought.text = safe_text_owned(thought.text);
            self.push(Cell::Thinking(thought));
            if let Some(id) = self.transcript.last_id()
                && let Some(committing) = self.committing
            {
                if committing.expanded {
                    self.transcript.expand(id);
                }
                if let Some((_, thoughts)) = self
                    .recent_commits
                    .iter_mut()
                    .rev()
                    .find(|(commit, _)| *commit == committing.seq)
                {
                    thoughts.push(id);
                }
            }
            self.note_context_turn_activity();
        }
    }

    /// Provisional output of the attempt being streamed.
    pub(super) fn stream(&mut self, stream: Stream, now: Instant) {
        match stream {
            Stream::Start => {
                self.clear_live();
                // The bridge delivers an attempt's end before the next
                // start, so an unconfirmed expansion can no longer be claimed.
                self.retired_expanded = false;
                self.live = Some(Live::default());
                self.live_layout = None;
                self.live_epoch = self.live_epoch.wrapping_add(1);
            }
            Stream::Text(_) | Stream::Reasoning(_) | Stream::Tool { .. } => {
                if let Some(live) = &mut self.live {
                    live.push(stream);
                    live.track(now);
                }
            }
            Stream::Clear => self.clear_live(),
            Stream::Owned(seq) => {
                if self.live.is_some() {
                    self.live_owner = Some(seq);
                } else if std::mem::take(&mut self.retired_expanded) {
                    // Confirmed after the SDK event retired the preview.
                    self.claim_retired(seq);
                }
            }
            Stream::Commit(seq) => {
                let expanded = self.expanded_commits.contains(&seq);
                // SDK events arrive in sequence order: anything at or below
                // this commit can no longer arrive.
                self.expanded_commits.retain(|&pending| pending > seq);
                if self.recent_commits.len() == RECENT_COMMITS {
                    self.recent_commits.pop_front();
                }
                self.recent_commits.push_back((seq, Vec::new()));
                self.committing = Some(Committing { seq, expanded });
            }
        }
    }
}
