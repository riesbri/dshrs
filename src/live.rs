//! Model output that is still streaming, before Harness commits it.

use crate::{
    display::{safe_text, safe_text_owned},
    stopwatch::Stopwatch,
    transport::Stream,
};
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Model output streaming in before Harness commits it.
#[derive(Default)]
pub struct Live {
    pub text: String,
    pub reasoning: String,
    /// The latest tool call whose arguments stream: sizes only.
    pub tool: Option<LiveTool>,
    /// The kind of the latest delta: the working verb follows it.
    pub latest: Option<LiveKind>,
    /// Where the row of reasoning being written starts, at a width.
    row: (usize, usize),
    /// How long the model has been thinking, once `track` keeps it.
    thinking: Stopwatch,
}

/// What kind of provisional output arrived last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveKind {
    Text,
    Reasoning,
    Tool,
}

/// A tool call the model is still writing (`Stream::Tool`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveTool {
    pub index: u64,
    pub name: Option<String>,
    pub bytes: u64,
}

impl LiveTool {
    /// `Write`, or `tool call` before the name is known.
    pub fn label(&self) -> String {
        self.name
            .as_deref()
            .map(crate::transcript::display_name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "tool call".into())
    }

    /// `Preparing Write… · 12.0 KB`, or without a size before any bytes:
    /// the active run's hint, or the provisional row before a run exists.
    pub fn status(&self) -> String {
        if self.bytes == 0 {
            format!("Preparing {}…", self.label())
        } else {
            format!(
                "Preparing {}… · {}",
                self.label(),
                crate::attachments::size(self.bytes)
            )
        }
    }
}

/// Where the first row of `text` ends when it does not fit in `width`: after
/// its last whole word, or inside a word wider than the row. A row has at
/// least one character, even one wider than it.
fn row_end(text: &str, width: usize) -> Option<usize> {
    let (mut used, mut word) = (0, 0);
    for (at, grapheme) in text.grapheme_indices(true) {
        let space = grapheme.chars().all(char::is_whitespace);
        used += grapheme.width();
        if used > width {
            // The space after a word that fills the row ends that word too.
            if space && at > 0 {
                return Some(at);
            }
            return Some(match (word, at) {
                (0, 0) => grapheme.len(),
                (0, at) => at,
                (word, _) => word,
            });
        }
        if space {
            word = at + grapheme.len();
        }
    }
    None
}

impl Live {
    /// Keeps the time spent thinking, as of the delta just added.
    pub fn track(&mut self, now: Instant) {
        if self.latest == Some(LiveKind::Reasoning) {
            self.thinking.run(now);
        } else {
            self.thinking.pause(now);
        }
    }

    pub fn thinking(&self) -> &Stopwatch {
        &self.thinking
    }

    /// The row of reasoning being written now, for a one-row view: the last
    /// line that has text, wrapped at `width`. Text already shown keeps its
    /// column, and a full row gives way to the next.
    pub fn thought_row(&mut self, width: usize) -> &str {
        let width = width.max(1);
        let text = self.reasoning.trim_end();
        let (at, mut start) = self.row;
        if at != width {
            start = 0;
        }
        let rest = &text[start.min(text.len())..];
        if let Some(line) = rest.rfind('\n') {
            start += line + 1;
        }
        loop {
            let rest = &text[start.min(text.len())..];
            start += rest.len() - rest.trim_start().len();
            let rest = rest.trim_start();
            match row_end(rest, width) {
                Some(end) if end < rest.len() => start += end,
                _ => break,
            }
        }
        self.row = (width, start);
        &text[start.min(text.len())..]
    }

    /// Finds the row of `thought_row` from scratch the next time.
    #[cfg(test)]
    pub fn forget_thought_row(&mut self) {
        self.row = (0, 0);
    }

    /// Adds one delta. The other [`Stream`] kinds start, end or attribute an
    /// attempt, which belongs to whoever holds this.
    pub fn push(&mut self, delta: Stream) {
        match delta {
            Stream::Text(text) => {
                let text = safe_text_owned(text);
                if !text.is_empty() {
                    self.latest = Some(LiveKind::Text);
                }
                self.text.push_str(&text);
            }
            Stream::Reasoning(text) => {
                let text = safe_text_owned(text);
                if !text.is_empty() {
                    self.latest = Some(LiveKind::Reasoning);
                }
                self.reasoning.push_str(&text);
            }
            // A later call supersedes an earlier one; a delayed frame for an
            // earlier call never brings it back.
            Stream::Tool { index, name, bytes }
                if self.tool.as_ref().is_none_or(|tool| index >= tool.index) =>
            {
                let name = name.map(|name| safe_text(&name));
                let known = self.tool.as_ref().filter(|tool| tool.index == index);
                // Order by arrival: after newer text or reasoning, a frame
                // that reports nothing new about the call (a resend, or a
                // coalesced size that was already shown) does not make
                // the call the latest output again.
                let advanced = known
                    .is_none_or(|tool| bytes > tool.bytes || (name.is_some() && name != tool.name));
                let name = name.or_else(|| known.and_then(|tool| tool.name.clone()));
                if advanced || self.latest == Some(LiveKind::Tool) {
                    self.latest = Some(LiveKind::Tool);
                }
                self.tool = Some(LiveTool { index, name, bytes });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thought_row_never_ends_inside_a_character() {
        let family = "👩\u{200d}👩\u{200d}👧";
        for (text, width, row) in [
            ("a漢", 2, "漢".to_owned()),
            ("aa漢", 3, "漢".to_owned()),
            (&format!("a{family}"), 2, family.to_owned()),
            (&format!("{family}{family}"), 3, family.to_owned()),
            // Wider than the row on its own: shown rather than nothing.
            ("漢字", 1, "字".to_owned()),
        ] {
            let mut live = Live::default();
            live.push(Stream::Reasoning(text.into()));
            assert_eq!(live.thought_row(width), row, "{text:?} at {width}");
        }
    }

    #[test]
    fn a_word_that_fills_the_thought_row_stays_on_it() {
        let mut live = Live::default();
        live.push(Stream::Reasoning("ab cd".into()));
        assert_eq!(live.thought_row(5), "ab cd");
        live.push(Stream::Reasoning(" ef".into()));
        assert_eq!(live.thought_row(5), "ef");
    }

    #[test]
    fn the_thought_row_is_the_same_however_the_text_arrives() {
        let text = "First, look at the parser and its callers.\n\n  Then 漢字漢字漢字漢字 and \
                    averyveryverylongidentifier_without_spaces ends here.\n\nDone \n";
        for width in [1, 2, 7, 20, 80] {
            let mut live = Live::default();
            for (at, delta) in text.char_indices() {
                live.push(Stream::Reasoning(delta.into()));
                let row = live.thought_row(width).to_owned();
                assert!(row.width() <= width.max(2), "{width}: {row:?}");
                let mut whole = Live::default();
                whole.push(Stream::Reasoning(text[..at + delta.len_utf8()].into()));
                assert_eq!(whole.thought_row(width), row, "width {width} at {at}");
                // A resize finds the row again.
                live.thought_row(width + 1);
            }
            assert!("Done".ends_with(live.thought_row(width)));
        }
    }
}
