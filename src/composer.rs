use crate::select::{Point, boundaries, identifier};
use std::ops::Range;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

mod blocks;
mod keys;
mod kill;

pub use blocks::{displayable, shown_inline};
pub use keys::{COMMAND, Edited, Replaced, chord};
pub use kill::{KillRing, Killed};

/// The largest draft the composer accepts, in bytes; also the derived
/// retention bound for per-session draft stashes in the app. A
/// paste that would cross it is refused without partial insertion. The
/// production ceiling is far above any prompt Harness can use; unit tests
/// use a small one so they can cross it without allocating hundreds of
/// megabytes.
#[cfg(not(test))]
pub(crate) const LIMIT: usize = 128 * 1024 * 1024;
#[cfg(test)]
pub(crate) const LIMIT: usize = 64 * 1024;

/// Undo keeps at most this many steps and this much draft text; a draft larger
/// than the byte budget is edited without undo rather than copied per edit.
const UNDO_STEPS: usize = 100;
const UNDO_BYTES: usize = 4 * 1024 * 1024;
/// A tab is drawn as this many spaces, moved over as one.
const TAB: &str = "    ";
/// Drawn between a marker and a character that would join it. Nothing joins a
/// zero-width space, and it takes no cell.
const APART: &str = "\u{200b}";
/// How far back from the caret an `@` file mention is looked for.
const MENTION_BYTES: usize = 1024;

/// The draft as it was before one undoable edit.
#[derive(Clone)]
struct Snapshot {
    text: String,
    cursor: usize,
    collapsed: Vec<std::ops::Range<usize>>,
    pastes: Vec<Paste>,
    has_paste: bool,
}

/// Consecutive edits of one kind at the caret undo together.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Type,
    Erase,
    Other,
}

/// An `@path` or `@"path with spaces` token that ends at the caret, following
/// Harness's `@file` grammar (`dsh-file-reference`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    pub range: Range<usize>,
    pub query: String,
    pub quoted: bool,
}

/// Multi-line prompt editor. `cursor` is a byte offset on a char boundary.
#[derive(Clone, Default)]
pub struct Composer {
    text: String,
    cursor: usize,
    collapsed: Vec<std::ops::Range<usize>>,
    /// Marker data for each collapsed range, index-aligned with `collapsed`.
    pastes: Vec<Paste>,
    next_paste_id: usize,
    has_paste: bool,
    /// Set where a block would be out of place, such as inside the text of one:
    /// all text is shown, up to this many bytes.
    plain_limit: Option<usize>,
    revision: u64,
    /// The visual column Up and Down aim for, kept while they repeat: the
    /// caret and text length it was set for, and the column.
    goal: Option<(usize, usize, usize)>,
    undo: Vec<Snapshot>,
    /// Steps taken back, for redo; any other edit empties it.
    redo: Vec<Snapshot>,
    /// The last edit's kind with the caret and length it left behind; the
    /// next edit joins it only when both still match.
    last_edit: Option<(Edit, usize, usize)>,
}

/// What a collapsed paste's marker shows. Only `replace_block` changes a
/// collapsed range's text, and counts its lines again: insertions shift the
/// range, and any removal that touches it drops it whole. So the line count
/// stays exact without rescanning the payload on every layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Paste {
    id: usize,
    lines: usize,
}

/// Lines in a collapsed paste as its marker reports them: CRLF, a lone CR and
/// a lone LF each end one, and the last line counts even when it is empty.
fn line_count(text: &str) -> usize {
    #[cfg(test)]
    tests::LINE_COUNTS.with(|counts| counts.set(counts.get() + 1));
    let mut previous = 0;
    1 + text
        .bytes()
        .filter(|&byte| {
            let ends = byte == b'\r' || byte == b'\n' && previous != b'\r';
            previous = byte;
            ends
        })
        .count()
}

/// Wrapped rows of the composer and where the cursor sits among them.
pub struct Layout {
    pub rows: Vec<String>,
    pub cursor: (usize, usize),
    /// Each row's start byte in the displayed draft; gaps hold undrawn
    /// wrap spaces or hard newlines. The row strings supply the lengths.
    starts: Vec<usize>,
    segments: Vec<Segment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedRange {
    pub source: Range<usize>,
    display: Range<usize>,
}

impl Layout {
    /// Map a nonempty drag in layout-relative cells to exact source bytes.
    /// On a wide glyph, the lower endpoint rounds down and the upper up.
    pub fn selection_range(&self, mut start: Point, mut end: Point) -> Option<SelectedRange> {
        if start == end {
            return None;
        }
        if (start.row, start.col) > (end.row, end.col) {
            std::mem::swap(&mut start, &mut end);
        }
        let (from, _) = boundaries(self.rows.get(start.row)?, start.col, usize::MAX);
        let (_, to) = boundaries(self.rows.get(end.row)?, 0, end.col);
        self.map_range(self.starts[start.row] + from..self.starts[end.row] + to)
    }

    /// The portion of a drawn row to tint, as row-relative byte offsets.
    pub fn selected_row(&self, index: usize, range: &SelectedRange) -> Option<Range<usize>> {
        let row = self.rows.get(index)?;
        let offset = self.starts[index];
        let start = range.display.start.saturating_sub(offset).min(row.len());
        let end = range.display.end.saturating_sub(offset).min(row.len());
        (start < end).then_some(start..end)
    }

    /// The source position a click at `point` puts the caret on: before the
    /// glyph under it, after the row's text, or at a marker's nearer edge.
    pub fn source_at(&self, point: Point) -> Option<usize> {
        let row = self.rows.get(point.row)?;
        let (byte, _) = boundaries(row, point.col, usize::MAX);
        let at = self.starts[point.row] + byte;
        Some(if self.segments.is_empty() {
            at
        } else {
            to_real(&self.segments, at)
        })
    }

    /// A marker is one atomic word. Ordinary words follow the transcript's
    /// rules and may continue across byte-contiguous wraps only.
    pub fn word_at(&self, point: Point) -> Option<SelectedRange> {
        let row = self.rows.get(point.row)?;
        let offset = self.starts[point.row];
        let mut col = 0;
        let (index, grapheme) = row.grapheme_indices(true).find(|(_, grapheme)| {
            col += grapheme.width();
            point.col < col
        })?;
        let mut from = index;
        let mut to = index + grapheme.len();
        let hit = offset + from..offset + to;
        if self
            .segments
            .iter()
            .any(|segment| segment.kind == SegmentKind::Paste && segment.touches(&hit))
        {
            return self.map_range(hit);
        }
        if grapheme.starts_with(char::is_whitespace) {
            return None;
        }
        if !identifier(grapheme) {
            return self.map_range(hit);
        }
        from -= identifier_bytes(row[..from].graphemes(true).rev());
        to += identifier_bytes(row[to..].graphemes(true));

        let (mut first, mut last) = (point.row, point.row);
        while from == 0 && first > 0 {
            let previous = &self.rows[first - 1];
            if self.starts[first - 1] + previous.len() != self.starts[first] {
                break;
            }
            let bytes = identifier_bytes(previous.graphemes(true).rev());
            if bytes == 0 {
                break;
            }
            first -= 1;
            from = previous.len() - bytes;
        }
        while to == self.rows[last].len() && last + 1 < self.rows.len() {
            if self.starts[last] + to != self.starts[last + 1] {
                break;
            }
            let bytes = identifier_bytes(self.rows[last + 1].graphemes(true));
            if bytes == 0 {
                break;
            }
            last += 1;
            to = bytes;
        }
        self.map_range(self.starts[first] + from..self.starts[last] + to)
    }

    fn map_range(&self, mut display: Range<usize>) -> Option<SelectedRange> {
        if display.is_empty() {
            return None;
        }
        let source = if self.segments.is_empty() {
            display.clone()
        } else {
            for segment in &self.segments {
                if segment.atomic() && segment.touches(&display) {
                    display.start = display.start.min(segment.display.start);
                    display.end = display.end.max(segment.display.end);
                }
            }
            to_real(&self.segments, display.start)..to_real(&self.segments, display.end)
        };
        Some(SelectedRange { source, display })
    }
}

fn identifier_bytes<'a>(graphemes: impl Iterator<Item = &'a str>) -> usize {
    graphemes.take_while(|g| identifier(g)).map(str::len).sum()
}

impl Composer {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Generation of the draft content and its collapsed-paste metadata.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Changes with every edit, and when the caret moves.
    pub fn position(&self) -> (u64, usize) {
        (self.revision, self.cursor)
    }

    /// Starts over with `text`: tabs stay, other controls are dropped.
    pub fn set(&mut self, text: &str) {
        self.clear();
        self.insert_plain(&unify_breaks(text));
    }

    /// A draft with exactly this text, `blocks` collapsed and the caret at the
    /// end. The ranges must come from a composer that held the same text.
    pub fn restored(text: &str, blocks: &[Range<usize>], pasted: bool) -> Self {
        let paste = |(index, range): (usize, &Range<usize>)| Paste {
            id: index + 1,
            lines: line_count(&text[range.clone()]),
        };
        Self {
            text: text.to_owned(),
            cursor: text.len(),
            collapsed: blocks.to_vec(),
            pastes: blocks.iter().enumerate().map(paste).collect(),
            next_paste_id: blocks.len(),
            has_paste: pasted,
            revision: 1,
            ..Self::default()
        }
    }

    /// A field for `text` that shows everything in it: what comes back from the
    /// kill ring is never a block, and no insertion takes it past `limit`.
    pub fn plain(text: &str, limit: usize) -> Self {
        Self {
            plain_limit: Some(limit),
            ..Self::restored(text, &[], true)
        }
    }

    pub fn clear(&mut self) {
        *self = Self {
            plain_limit: self.plain_limit,
            revision: self.revision + 1,
            ..Self::default()
        };
    }

    pub fn insert(&mut self, ch: char) {
        if !self.fits(ch.len_utf8()) {
            return;
        }
        // Each typed word is its own undo step.
        if !ch.is_whitespace() && self.text[..self.cursor].ends_with(char::is_whitespace) {
            self.last_edit = None;
        }
        self.checkpoint(Edit::Type);
        self.insert_raw(ch);
        self.edited(Edit::Type);
    }

    /// Whether `bytes` more stay within what this draft may hold.
    fn fits(&self, bytes: usize) -> bool {
        let limit = self.plain_limit.map_or(LIMIT, |limit| limit.min(LIMIT));
        self.text.len().saturating_add(bytes) <= limit
    }

    /// Remembers the draft before an edit, unless the edit continues the last.
    fn checkpoint(&mut self, kind: Edit) {
        if kind != Edit::Other && self.last_edit == Some((kind, self.cursor, self.text.len())) {
            return;
        }
        self.redo.clear();
        if self.text.len() > UNDO_BYTES {
            self.undo.clear();
            return;
        }
        self.undo.push(Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
            collapsed: self.collapsed.clone(),
            pastes: self.pastes.clone(),
            has_paste: self.has_paste,
        });
        let mut bytes: usize = self.undo.iter().map(|step| step.text.len()).sum();
        while self.undo.len() > UNDO_STEPS || bytes > UNDO_BYTES {
            bytes -= self.undo.remove(0).text.len();
        }
    }

    fn edited(&mut self, kind: Edit) {
        self.last_edit = Some((kind, self.cursor, self.text.len()));
    }

    /// Replaces `range`, widened to whole collapsed pastes, with what `insert`
    /// adds at the caret, as one undoable edit. When `insert` returns false the
    /// draft stays as it was.
    pub fn replace_range(
        &mut self,
        range: Range<usize>,
        insert: impl FnOnce(&mut Self) -> bool,
    ) -> bool {
        let before = self.clone();
        self.checkpoint(Edit::Other);
        let undo = std::mem::take(&mut self.undo);
        let (mut start, mut end) = (range.start, range.end);
        for paste in &self.collapsed {
            if paste.start < range.end && range.start < paste.end {
                start = start.min(paste.start);
                end = end.max(paste.end);
            }
        }
        self.remove(start, end);
        self.cursor = start;
        self.settle();
        self.last_edit = None;
        if !insert(self) {
            *self = before;
            return false;
        }
        self.undo = undo;
        true
    }

    /// Restores the draft before the last edit; false when there is none.
    pub fn undo(&mut self) -> bool {
        while let Some(step) = self.undo.pop() {
            // An edit that changed nothing (Backspace at the start) is not a step.
            if step.text == self.text && step.collapsed == self.collapsed {
                continue;
            }
            let undone = self.restore(step);
            if undone.text.len() > UNDO_BYTES {
                self.redo.clear();
            } else {
                self.redo.push(undone);
            }
            return true;
        }
        false
    }

    /// Repeats the edit last undone; false when there is none.
    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.pop() else {
            return false;
        };
        let undone = self.restore(step);
        self.undo.push(undone);
        true
    }

    /// Swaps the draft for a snapshot and returns the draft as one.
    fn restore(&mut self, step: Snapshot) -> Snapshot {
        self.revision += 1;
        self.goal = None;
        self.last_edit = None;
        // Clearing starts the numbers over; what comes back keeps its own.
        let numbers = step.pastes.iter().map(|paste| paste.id);
        self.next_paste_id = numbers.fold(self.next_paste_id, usize::max);
        Snapshot {
            text: std::mem::replace(&mut self.text, step.text),
            cursor: std::mem::replace(&mut self.cursor, step.cursor),
            collapsed: std::mem::replace(&mut self.collapsed, step.collapsed),
            pastes: std::mem::replace(&mut self.pastes, step.pastes),
            has_paste: std::mem::replace(&mut self.has_paste, step.has_paste),
        }
    }

    /// Replaces the whole draft as one undoable edit. Returns false, leaving
    /// the draft alone, when the text would exceed the limit.
    pub fn replace(&mut self, text: &str) -> bool {
        if text.len() > LIMIT {
            return false;
        }
        self.checkpoint(Edit::Other);
        let undo = std::mem::take(&mut self.undo);
        self.set(text);
        self.undo = undo;
        self.last_edit = None;
        true
    }

    /// The `@` mention the caret is completing, if any. An `@` inside a word,
    /// such as an email address, is not one.
    pub fn mention(&self) -> Option<Mention> {
        let mut from = self.cursor.saturating_sub(MENTION_BYTES);
        while !self.text.is_char_boundary(from) {
            from += 1;
        }
        let before = &self.text[from..self.cursor];
        let line = before.rfind('\n').map_or(0, |at| at + 1);
        let starts_token = |at: usize| {
            before[..at]
                .chars()
                .next_back()
                .map_or(from == 0, char::is_whitespace)
        };
        let quoted = before[line..]
            .rfind("@\"")
            .map(|at| line + at)
            .filter(|&at| starts_token(at) && !before[at + 2..].contains('"'));
        let (start, skip) = match quoted {
            Some(at) => (at, 2),
            None => {
                let at = before
                    .char_indices()
                    .rev()
                    .find(|(_, ch)| ch.is_whitespace())
                    .map_or(0, |(at, ch)| at + ch.len_utf8());
                if !before[at..].starts_with('@')
                    || before[at..].starts_with("@\"")
                    || !starts_token(at)
                {
                    return None;
                }
                (at, 1)
            }
        };
        let range = from + start..self.cursor;
        if self
            .collapsed
            .iter()
            .any(|paste| paste.start < range.end && range.start < paste.end)
        {
            return None;
        }
        Some(Mention {
            query: before[start + skip..].to_owned(),
            quoted: skip == 2,
            range,
        })
    }

    /// Whether the draft is a shell command: it starts with a `!` that is on
    /// screen, not inside a collapsed paste.
    pub fn is_shell_command(&self) -> bool {
        self.text.starts_with('!') && self.collapsed.first().is_none_or(|paste| paste.start > 0)
    }

    /// The word of a shell command (`!…`) that ends at the caret, for path
    /// completion, with its escapes resolved. `None` inside quotes.
    pub fn shell_word(&self) -> Option<Mention> {
        let before = self.text[..self.cursor].strip_prefix('!')?;
        let (mut start, mut query, mut quote) = (1, String::new(), None);
        let mut chars = before.char_indices();
        while let Some((at, ch)) = chars.next() {
            match (quote, ch) {
                (Some(open), _) if ch == open => quote = None,
                (Some('\''), _) => {}
                (_, '\\') => query.extend(chars.next().map(|(_, ch)| ch)),
                (Some(_), _) => {}
                (None, '\'' | '"') => quote = Some(ch),
                (None, _) if ch.is_whitespace() || "=<>|;&(".contains(ch) => {
                    start = 1 + at + ch.len_utf8();
                    query.clear();
                }
                (None, _) => query.push(ch),
            }
        }
        let range = start..self.cursor;
        let plain = quote.is_none() && !self.text[range.clone()].contains(['\'', '"']);
        plain.then_some(Mention {
            range,
            query,
            quoted: false,
        })
    }

    /// Replaces a mention with its completed spelling as one undoable edit.
    pub fn complete_mention(&mut self, mention: &Mention, text: &str) {
        self.checkpoint(Edit::Other);
        self.remove(mention.range.start, mention.range.end);
        self.cursor = mention.range.start;
        for ch in text.chars() {
            self.insert_raw(ch);
        }
        self.last_edit = None;
    }

    fn insert_raw(&mut self, ch: char) {
        if (ch == '\n' || !ch.is_control()) && self.fits(ch.len_utf8()) {
            self.shift_insert(ch.len_utf8());
            self.text.insert(self.cursor, ch);
            self.cursor += ch.len_utf8();
            self.revision += 1;
            self.settle();
        }
    }

    /// After an edit, move the caret forward to a grapheme boundary: an
    /// insertion or deletion can join graphemes around it (a base typed in
    /// front of an orphan combining mark, say). Forward, so the next key
    /// still lands after what was typed.
    fn settle(&mut self) {
        if let Some(range) = self
            .collapsed
            .iter()
            .find(|r| r.start < self.cursor && self.cursor < r.end)
        {
            self.cursor = range.end;
        } else {
            let (from, plain) = self.plain_around(self.cursor);
            if !is_boundary(plain, self.cursor - from) {
                self.cursor = from + boundary_after(plain, self.cursor - from);
            }
        }
    }

    /// Where the plain text around `at` starts, and that text up to the next
    /// block. Graphemes are found in it alone, so that a character beside a
    /// block never joins one inside: a block's edge is always a caret stop.
    /// `at` must not be inside a block.
    fn plain_around(&self, at: usize) -> (usize, &str) {
        let next = self.collapsed.partition_point(|block| block.end <= at);
        let from = next
            .checked_sub(1)
            .map_or(0, |last| self.collapsed[last].end);
        let to = self
            .collapsed
            .get(next)
            .map_or(self.text.len(), |block| block.start);
        (from, &self.text[from..to])
    }

    /// Inserts text into a field: tabs become spaces, other controls go.
    pub fn paste(&mut self, text: &str) {
        self.insert_plain(&unify_breaks(text).replace('\t', TAB));
    }

    fn insert_plain(&mut self, text: &str) {
        let kept: String = text
            .chars()
            .filter(|ch| matches!(ch, '\n' | '\t') || !ch.is_control())
            .collect();
        if kept.is_empty() || !self.fits(kept.len()) {
            return;
        }
        self.checkpoint(Edit::Other);
        self.insert_text(&kept);
        self.settle();
        self.last_edit = None;
    }

    /// Inserts exact text at the caret, as one undoable edit. Returns false
    /// if it is too large or has characters the composer cannot draw for what
    /// they are; callers may collapse it instead.
    pub fn paste_exact(&mut self, text: &str) -> bool {
        if !self.fits(text.len()) || !blocks::displayable(text) {
            return false;
        }
        if text.is_empty() {
            return true;
        }
        self.checkpoint(Edit::Other);
        self.insert_text(text);
        self.has_paste = true;
        self.settle();
        self.last_edit = None;
        true
    }

    fn insert_text(&mut self, text: &str) {
        self.shift_insert(text.len());
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.revision += 1;
    }

    /// Whether this draft has received pasted text since it was cleared.
    pub fn has_paste(&self) -> bool {
        self.has_paste
    }

    /// Whether all draft text is visible as one printable line. A collapsed
    /// paste block hides its full text, and control characters would not be
    /// drawn safely, so neither may become command input.
    pub fn is_visible_single_line(&self) -> bool {
        self.collapsed.is_empty() && !self.text.chars().any(char::is_control)
    }

    /// Insert an exact paste as one editable unit while retaining its full text.
    pub fn paste_collapsed(&mut self, text: &str) -> bool {
        if self.text.len().saturating_add(text.len()) > LIMIT {
            return false;
        }
        if text.is_empty() {
            return true;
        }
        self.checkpoint(Edit::Other);
        let start = self.cursor;
        self.shift_insert(text.len());
        self.text.insert_str(start, text);
        self.cursor += text.len();
        let index = self.collapsed.partition_point(|r| r.start < start);
        self.next_paste_id += 1;
        self.collapsed.insert(index, start..self.cursor);
        self.pastes.insert(
            index,
            Paste {
                id: self.next_paste_id,
                lines: line_count(text),
            },
        );
        self.has_paste = true;
        self.revision += 1;
        true
    }

    /// Insert a recovered draft around/inside this one while keeping this
    /// composer's cursor and collapsed-paste metadata attached to its own text,
    /// and preserving the recovered composer's collapsed pastes. `replace`
    /// must be a char-boundary byte range that does not cut through a collapsed
    /// paste; `before` and `after` are caller-supplied separators around the
    /// recovered text. Returns false without mutating when the range is
    /// invalid, cuts a paste, or the combined draft would exceed [`LIMIT`].
    pub fn splice_recovered(
        &mut self,
        replace: std::ops::Range<usize>,
        recovered: &Composer,
        before: &str,
        after: &str,
    ) -> bool {
        let (start, end) = (replace.start, replace.end);
        if start > end
            || end > self.text.len()
            || !self.text.is_char_boundary(start)
            || !self.text.is_char_boundary(end)
            || self
                .collapsed
                .iter()
                .any(|range| range.start < end && start < range.end)
        {
            return false;
        }
        let removed = end - start;
        let inserted = before.len() + recovered.text.len() + after.len();
        let new_len = self.text.len() - removed + inserted;
        if new_len > LIMIT {
            return false;
        }
        self.checkpoint(Edit::Other);
        let mut text = String::with_capacity(new_len);
        text.push_str(&self.text[..start]);
        text.push_str(before);
        text.push_str(&recovered.text);
        text.push_str(after);
        text.push_str(&self.text[end..]);

        // A nonempty collapsed paste cannot overlap the replaced range (above),
        // so it is either wholly before it or at/after its end.
        let delta = inserted as isize - removed as isize;
        let mut ranges: Vec<(std::ops::Range<usize>, Paste)> = self
            .collapsed
            .iter()
            .cloned()
            .zip(self.pastes.iter().copied())
            .map(|(mut range, paste)| {
                if range.start >= end {
                    range.start = (range.start as isize + delta) as usize;
                    range.end = (range.end as isize + delta) as usize;
                }
                (range, paste)
            })
            .collect();
        let offset = start + before.len();
        let mut next_id = self.next_paste_id.max(recovered.next_paste_id);
        for (range, paste) in recovered.collapsed.iter().zip(&recovered.pastes) {
            next_id += 1;
            ranges.push((
                offset + range.start..offset + range.end,
                Paste {
                    id: next_id,
                    lines: paste.lines,
                },
            ));
        }
        self.next_paste_id = next_id;
        ranges.sort_by_key(|(range, _)| range.start);
        self.collapsed = ranges.iter().map(|(range, _)| range.clone()).collect();
        self.pastes = ranges.into_iter().map(|(_, paste)| paste).collect();

        if self.cursor >= end {
            self.cursor = (self.cursor as isize + delta) as usize;
        } else if self.cursor > start {
            self.cursor = start;
        }
        self.text = text;
        self.has_paste |= recovered.has_paste || !recovered.collapsed.is_empty();
        self.revision += 1;
        self.settle();
        self.goal = None;
        true
    }

    /// Byte ranges in the expanded text occupied by atomic pastes.
    pub fn collapsed_pastes(&self) -> &[std::ops::Range<usize>] {
        &self.collapsed
    }

    /// The atomic paste immediately before or after the cursor.
    #[cfg(test)]
    pub fn paste_at_cursor(&self) -> Option<&str> {
        self.collapsed
            .iter()
            .find(|r| r.end == self.cursor)
            .or_else(|| self.collapsed.iter().find(|r| r.start == self.cursor))
            .map(|r| &self.text[r.clone()])
    }

    fn shift_insert(&mut self, len: usize) {
        for range in &mut self.collapsed {
            if range.start >= self.cursor {
                range.start += len;
                range.end += len;
            }
        }
    }

    fn remove(&mut self, start: usize, end: usize) {
        if start == end {
            return;
        }
        self.text.drain(start..end);
        self.revision += 1;
        let mut index = 0;
        self.collapsed.retain(|r| {
            let keep = r.end <= start || r.start >= end;
            if keep {
                index += 1;
            } else {
                self.pastes.remove(index);
            }
            keep
        });
        for range in &mut self.collapsed {
            if range.start >= end {
                range.start -= end - start;
                range.end -= end - start;
            }
        }
    }

    /// The previous caret stop: a grapheme boundary, or the start of a
    /// collapsed paste (which is one unit).
    fn prev(&self, at: usize) -> usize {
        if let Some(r) = self.collapsed.iter().find(|r| r.end == at) {
            return r.start;
        }
        let (from, plain) = self.plain_around(at);
        from + boundary_before(plain, at - from)
    }

    /// The next caret stop: a grapheme boundary, or the end of a collapsed
    /// paste.
    fn next(&self, at: usize) -> usize {
        if let Some(r) = self.collapsed.iter().find(|r| r.start == at) {
            return r.end;
        }
        let (from, plain) = self.plain_around(at);
        from + boundary_after(plain, at - from)
    }

    fn line_start(&self) -> usize {
        let mut at = self.cursor;
        while at > 0 {
            let prev = self.prev(at);
            if self.text[prev..at].ends_with('\n') && self.block_ending(at).is_none() {
                break;
            }
            at = prev;
        }
        at
    }

    fn line_end(&self) -> usize {
        let mut at = self.cursor;
        while at < self.text.len() {
            let next = self.next(at);
            if self.text[at..next].ends_with('\n') && self.block_starting(at).is_none() {
                break;
            }
            at = next;
        }
        at
    }

    /// Moves the caret to a position from [`Layout::source_at`], or the next
    /// caret stop after it.
    pub fn place(&mut self, at: usize) {
        if at <= self.text.len() && self.text.is_char_boundary(at) {
            self.cursor = at;
            self.settle();
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.prev(self.cursor);
    }

    pub fn right(&mut self) {
        self.cursor = self.next(self.cursor);
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    fn block_ending(&self, at: usize) -> Option<&Range<usize>> {
        self.collapsed.iter().find(|range| range.end == at)
    }

    fn block_starting(&self, at: usize) -> Option<&Range<usize>> {
        self.collapsed.iter().find(|range| range.start == at)
    }

    /// Where the word at or before the caret starts. A block is one word,
    /// whatever its text.
    fn word_start(&self, word: WordRule) -> usize {
        let mut at = self.cursor;
        let mut inside = None;
        while at > 0 {
            if let Some(block) = self.block_ending(at) {
                return if inside.is_none() { block.start } else { at };
            }
            let prev = self.prev(at);
            let part = word(&self.text[prev..at]);
            if inside.is_some() && (part != inside || part == Some(WordPart::Ideograph)) {
                break;
            }
            inside = part;
            at = prev;
        }
        at
    }

    /// Where the word at or after the caret ends.
    fn word_end(&self, word: WordRule) -> usize {
        let mut at = self.cursor;
        let mut inside = None;
        while at < self.text.len() {
            if let Some(block) = self.block_starting(at) {
                return if inside.is_none() { block.end } else { at };
            }
            let next = self.next(at);
            let part = word(&self.text[at..next]);
            if inside.is_some() && (part != inside || part == Some(WordPart::Ideograph)) {
                break;
            }
            inside = part;
            at = next;
        }
        at
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start(letters);
    }

    pub fn word_right(&mut self) {
        self.cursor = self.word_end(letters);
    }

    pub fn backspace(&mut self) {
        let start = self.prev(self.cursor);
        if start == self.cursor {
            return;
        }
        self.checkpoint(Edit::Erase);
        self.remove(start, self.cursor);
        self.cursor = start;
        self.settle();
        self.edited(Edit::Erase);
    }

    pub fn delete(&mut self) {
        let end = self.next(self.cursor);
        if end == self.cursor {
            return;
        }
        self.checkpoint(Edit::Erase);
        self.remove(self.cursor, end);
        self.settle();
        self.edited(Edit::Erase);
    }

    /// Ctrl-W: delete back to whitespace, or one block.
    pub fn delete_word(&mut self) -> Killed {
        self.cut(self.word_start(spaced)..self.cursor)
    }

    /// Alt-Backspace: delete back over letters and digits.
    pub fn delete_word_left(&mut self) -> Killed {
        self.cut(self.word_start(letters)..self.cursor)
    }

    /// Alt-D: delete to the end of the word.
    pub fn delete_word_right(&mut self) -> Killed {
        self.cut(self.cursor..self.word_end(letters))
    }

    /// Ctrl-U: delete to the start of the line, or the newline before it.
    pub fn kill_line_start(&mut self) -> Killed {
        let start = match self.line_start() {
            start if start == self.cursor => self.prev(self.cursor),
            start => start,
        };
        self.cut(start..self.cursor)
    }

    /// Ctrl-K: delete to the end of the line, or the newline after it.
    pub fn kill_line_end(&mut self) -> Killed {
        let end = match self.line_end() {
            end if end == self.cursor => self.next(self.cursor),
            end => end,
        };
        self.cut(self.cursor..end)
    }

    /// Moves to the visual row above at the preferred column; false on the
    /// first row, where Up belongs to history. `width` is the composer's
    /// text width as drawn.
    pub fn up(&mut self, width: usize) -> bool {
        self.vertical(width, false)
    }

    /// Moves to the visual row below; false on the last row.
    pub fn down(&mut self, width: usize) -> bool {
        self.vertical(width, true)
    }

    fn vertical(&mut self, width: usize, down: bool) -> bool {
        let goal = self
            .goal
            .filter(|&(cursor, length, _)| cursor == self.cursor && length == self.text.len())
            .map(|(_, _, column)| column);
        let moved = if self.draws_plainly() {
            visual_move(&self.text, self.cursor, width, down, goal, |_| true)
        } else {
            // Move in the text as drawn, where a paste is one marker and a tab
            // is spaces. Only their edges are stops, so a row that lies wholly inside a
            // wrapped marker is skipped and the result maps back exactly.
            let (display, segments) = self.collapsed_display_mapped();
            let inside = |at: usize| {
                segment_at(&segments, at)
                    .is_some_and(|segment| segment.atomic() && segment.display.start < at)
            };
            visual_move(&display.text, display.cursor, width, down, goal, |at| {
                !inside(at)
            })
            .map(|(at, column)| (to_real(&segments, at), column))
        };
        match moved {
            Some((at, column)) => {
                self.cursor = at;
                self.goal = Some((self.cursor, self.text.len(), column));
                true
            }
            None => false,
        }
    }

    /// A single-line search viewport, with one display cell reserved for the caret.
    pub fn search_window(&self, width: usize) -> (&str, usize) {
        let budget = width.saturating_sub(1);
        let mut start = self.cursor;
        let mut column = 0;
        for (index, ch) in self.text[..self.cursor].char_indices().rev() {
            let next = column + ch.width().unwrap_or(0);
            if next > budget {
                break;
            }
            start = index;
            column = next;
        }
        let mut used = 0;
        let end = self.text[start..]
            .char_indices()
            .find_map(|(offset, ch)| {
                used += ch.width().unwrap_or(0);
                (used > width).then_some(start + offset)
            })
            .unwrap_or(self.text.len());
        (&self.text[start..end], column)
    }

    /// Whether the draft is drawn as it is, with nothing standing for a block,
    /// a tab or a CRLF.
    fn draws_plainly(&self) -> bool {
        self.collapsed.is_empty() && !self.text.bytes().any(|b| matches!(b, b'\t' | b'\r'))
    }

    /// The draft as displayed, and how its offsets map back to the real text.
    fn collapsed_display_mapped(&self) -> (Composer, Vec<Segment>) {
        let mut display = Composer::default();
        let mut segments: Vec<Segment> = Vec::new();
        let mut push = |kind: SegmentKind, real: Range<usize>, drawn: &str| {
            let mut start = display.text.len();
            // What stands for a block or a tab must not join a character
            // beside it, or the edge between them would not be a place.
            display.text.push_str(drawn);
            let joined = !is_boundary(&display.text, start);
            display.text.truncate(start);
            if joined {
                display.text.push_str(APART);
                match segments.last_mut() {
                    Some(last) if kind == SegmentKind::Text => {
                        start += APART.len();
                        last.display.end = start;
                    }
                    _ => {}
                }
            }
            if self.cursor == real.end {
                display.cursor = display.text.len() + drawn.len();
            } else if real.contains(&self.cursor) {
                display.cursor = start + self.cursor - real.start;
            }
            display.text.push_str(drawn);
            segments.push(Segment {
                display: start..display.text.len(),
                real,
                kind,
            });
        };
        let plain = |push: &mut dyn FnMut(SegmentKind, Range<usize>, &str), from, to| {
            let mut at = from;
            for (offset, mark) in self.text[from..to].match_indices(['\t', '\r']) {
                let start = from + offset;
                let (end, drawn) = match mark {
                    "\t" => (start + 1, TAB),
                    _ if self.text[start + 1..to].starts_with('\n') => (start + 2, "\n"),
                    _ => continue,
                };
                if at < start {
                    push(SegmentKind::Text, at..start, &self.text[at..start]);
                }
                push(SegmentKind::Mark, start..end, drawn);
                at = end;
            }
            push(SegmentKind::Text, at..to, &self.text[at..to]);
        };
        let mut at = 0;
        for (range, Paste { id, lines }) in self.collapsed.iter().zip(&self.pastes) {
            plain(&mut push, at, range.start);
            let unit = if *lines == 1 { "line" } else { "lines" };
            let marker = format!("[Pasted text {id}: {lines} {unit}]");
            push(SegmentKind::Paste, range.clone(), &marker);
            at = range.end;
        }
        plain(&mut push, at, self.text.len());
        (display, segments)
    }

    /// Word-wraps to `width` columns for display; the text itself is never
    /// changed. Rows break after a space, inside a word only when it is wider
    /// than a row, and never inside a grapheme (so combining marks, emoji and
    /// ZWJ sequences stay whole and are measured as Ratatui draws them). The
    /// caret column never exceeds `width`, which is the cell after the row.
    pub fn layout(&self, width: usize) -> Layout {
        if self.draws_plainly() {
            self.display_layout(width, Vec::new())
        } else {
            let (display, segments) = self.collapsed_display_mapped();
            display.display_layout(width, segments)
        }
    }

    fn display_layout(&self, width: usize, segments: Vec<Segment>) -> Layout {
        let width = width.max(1);
        let rows = visual_rows(&self.text, width);
        let mut cursor = caret(&self.text, &rows, self.cursor, width);
        let (mut starts, mut lines): (Vec<_>, Vec<_>) = rows
            .iter()
            .map(|row| (row.start, self.text[row.start..row.end].to_owned()))
            .unzip();
        // A full last row leaves the caret on a fresh row, not on the border.
        if self.cursor == self.text.len() && cursor.1 >= width {
            starts.push(self.text.len());
            lines.push(String::new());
            cursor = (lines.len() - 1, 0);
        }
        Layout {
            rows: lines,
            cursor,
            starts,
            segments,
        }
    }
}

/// A stretch of the displayed draft and the real text it stands for.
struct Segment {
    display: std::ops::Range<usize>,
    real: std::ops::Range<usize>,
    kind: SegmentKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SegmentKind {
    Text,
    /// A collapsed paste's marker.
    Paste,
    /// Spaces that stand for a tab, or the break of a CRLF.
    Mark,
}

impl Segment {
    /// No position inside it is a caret stop.
    fn atomic(&self) -> bool {
        self.kind != SegmentKind::Text
    }

    fn touches(&self, range: &Range<usize>) -> bool {
        self.display.start < range.end && range.start < self.display.end
    }
}

/// The segment that draws the byte at `at`. Segments are in order.
fn segment_at(segments: &[Segment], at: usize) -> Option<&Segment> {
    let index = segments.partition_point(|segment| segment.display.end <= at);
    segments
        .get(index)
        .filter(|segment| segment.display.contains(&at))
}

/// The real offset for a displayed one; inside a marker, its nearer edge.
fn to_real(segments: &[Segment], at: usize) -> usize {
    match segment_at(segments, at) {
        Some(segment) if segment.atomic() => {
            let middle = segment.display.start + segment.display.len() / 2;
            if at == segment.display.start || at < middle {
                segment.real.start
            } else {
                segment.real.end
            }
        }
        Some(segment) => segment.real.start + (at - segment.display.start),
        None => segments.last().map_or(0, |segment| segment.real.end),
    }
}

fn unify_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Runs of one part make a word; `None` separates words.
type WordRule = fn(&str) -> Option<WordPart>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordPart {
    Letters,
    Hiragana,
    Katakana,
    /// A word of its own: nothing in the text says where Chinese words end.
    Ideograph,
}

/// Ctrl-W's words: everything between whitespace.
fn spaced(grapheme: &str) -> Option<WordPart> {
    (!grapheme.starts_with(char::is_whitespace)).then_some(WordPart::Letters)
}

/// The other keys' words: letters and digits, as in Claude Code.
fn letters(grapheme: &str) -> Option<WordPart> {
    let ch = grapheme.chars().next().filter(|ch| ch.is_alphanumeric())?;
    Some(match ch {
        '\u{3041}'..='\u{309f}' => WordPart::Hiragana,
        '\u{30a0}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{ff66}'..='\u{ff9d}' => {
            WordPart::Katakana
        }
        '\u{3005}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{3ffff}' => WordPart::Ideograph,
        _ => WordPart::Letters,
    })
}

/// One drawn row of the draft, as byte offsets into its text.
struct VisualRow {
    /// Where its logical line starts and ends (the newline or text end).
    line: usize,
    line_end: usize,
    /// The drawn bytes. A space that ends a soft break sits after `end`.
    start: usize,
    end: usize,
}

/// The draft's rows at `width`: the one source of soft breaks for drawing,
/// caret placement and Up/Down.
fn visual_rows(text: &str, width: usize) -> Vec<VisualRow> {
    let mut rows = Vec::new();
    let mut offset = 0;
    for line in text.split('\n') {
        let line_end = offset + line.len();
        rows.extend(wrap(line, width).into_iter().map(|(start, end)| VisualRow {
            line: offset,
            line_end,
            start: offset + start,
            end: offset + end,
        }));
        offset = line_end + 1;
    }
    rows
}

/// Where the caret at byte `at` is drawn: (row, column). The last row of
/// its line that starts at or before it holds it, so a caret on a soft
/// break starts the next row and one on a hung space ends the row it ended.
/// A caret inside a grapheme is drawn at the grapheme's start.
fn caret(text: &str, rows: &[VisualRow], at: usize, width: usize) -> (usize, usize) {
    let row = rows
        .iter()
        .rposition(|row| row.line <= at && at <= row.line_end && row.start <= at)
        .unwrap_or(0);
    let VisualRow {
        start, line_end, ..
    } = rows[row];
    let line = &text[..line_end];
    let column = text[start..grapheme_floor(line, start, at.min(line_end))].width();
    (row, column.min(width))
}

/// The caret stop on the nearest row above or below the caret that has a
/// `reachable` stop, nearest the goal column (the last at or before it, or
/// failing that the first after it), and the goal column to keep. `None`
/// when no row in that direction has one: Up or Down then belongs to
/// history. A returned stop is always on a different drawn row.
fn visual_move(
    text: &str,
    at: usize,
    width: usize,
    down: bool,
    goal: Option<usize>,
    reachable: impl Fn(usize) -> bool,
) -> Option<(usize, usize)> {
    let width = width.max(1);
    let rows = visual_rows(text, width);
    let (mut row, mut column) = caret(text, &rows, at, width);
    // The caret alone on a fresh row past a full last row.
    if at == text.len() && column >= width {
        row = rows.len();
        column = 0;
    }
    let goal = goal.unwrap_or(column);
    let mut target = row;
    loop {
        target = if down {
            target
                .checked_add(1)
                .filter(|&target| target < rows.len())?
        } else {
            target.checked_sub(1)?
        };
        let VisualRow {
            start, line_end, ..
        } = rows[target];
        // Stops on this row end before the next row of the same line begins;
        // the last row of a line also owns the line's end.
        let limit = match rows.get(target + 1) {
            Some(next) if next.start <= line_end && next.line == rows[target].line => next.start,
            _ => line_end + 1,
        };
        let line = &text[..line_end];
        let (mut before, mut after) = (None, None);
        for stop in line[start..]
            .grapheme_indices(true)
            .map(|(offset, _)| start + offset)
            .chain(std::iter::once(line_end))
            .filter(|&stop| stop < limit)
        {
            let column = text[start..stop].width();
            // The end of a full last row is drawn on a fresh row below it
            // (see `layout`), so it is not a stop on this row.
            if stop == text.len() && column >= width || !reachable(stop) {
                continue;
            }
            if column <= goal {
                before = Some(stop);
            } else {
                after.get_or_insert(stop);
                break;
            }
        }
        if let Some(stop) = before.or(after) {
            return Some((stop, goal));
        }
    }
}

// The boundary helpers below use `GraphemeCursor`, which usually decides
// from the characters next to `at`. Some rules need more context: a run of
// regional indicators (flags) or an emoji ZWJ sequence makes it look back
// across that run, so the cost is proportional to such a run, not constant.

/// Whether `at` is a grapheme boundary of `text`.
fn is_boundary(text: &str, at: usize) -> bool {
    GraphemeCursor::new(at, text.len(), true)
        .is_boundary(text, 0)
        .unwrap_or(true)
}

/// The grapheme boundary before `at` (0 at the start).
fn boundary_before(text: &str, at: usize) -> usize {
    GraphemeCursor::new(at, text.len(), true)
        .prev_boundary(text, 0)
        .ok()
        .flatten()
        .unwrap_or(0)
}

/// The grapheme boundary after `at` (the end at the end).
fn boundary_after(text: &str, at: usize) -> usize {
    GraphemeCursor::new(at, text.len(), true)
        .next_boundary(text, 0)
        .ok()
        .flatten()
        .unwrap_or(text.len())
}

/// Byte ranges of `line`'s rows at `width` columns.
///
/// - A row breaks after its last space when the next word does not fit; a
///   word wider than a row is split between graphemes. Exactly one space is
///   consumed by each soft break and not drawn; every other space is.
/// - The one space at which a row overflows hangs: it is part of no row, so
///   the next row does not start with it, and a caret on it sits just past
///   the row's end. Further spaces in that run are kept as typed, at the
///   start of the next row, so indentation and spacing stay visible.
/// - Zero-width graphemes never start a row on their own.
fn wrap(line: &str, width: usize) -> Vec<(usize, usize)> {
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, 0);
    // Byte just after the last space on this row, and the width up to it.
    let mut opening: Option<(usize, usize)> = None;
    let mut previous_space = false;
    for (index, grapheme) in line.grapheme_indices(true) {
        let cells = grapheme.width();
        let space = grapheme == " ";
        if used + cells > width && used > 0 && cells > 0 {
            if space && !previous_space {
                rows.push((start, index));
                start = index + 1;
                used = 0;
                opening = None;
                previous_space = true;
                continue;
            }
            match opening.filter(|(at, _)| *at > start && !space) {
                Some((at, before)) => {
                    // The breaking space is not drawn; any before it are.
                    rows.push((start, at - 1));
                    start = at;
                    used -= before;
                }
                None => {
                    rows.push((start, index));
                    start = index;
                    used = 0;
                }
            }
            opening = None;
            // What followed the space may still leave no room (a wide glyph).
            if used + cells > width && used > 0 {
                rows.push((start, index));
                start = index;
                used = 0;
            }
        }
        used += cells;
        if space {
            opening = Some((index + 1, used));
        }
        previous_space = space;
    }
    rows.push((start, line.len()));
    rows
}

/// The last grapheme boundary of `line` at or before `at`, counting from
/// `start`. A caret inside a cluster (between a base and its combining mark,
/// say) is shown at the cluster's start.
fn grapheme_floor(line: &str, start: usize, at: usize) -> usize {
    line[start..]
        .grapheme_indices(true)
        .map(|(offset, _)| start + offset)
        .chain(std::iter::once(line.len()))
        .take_while(|boundary| *boundary <= at)
        .last()
        .unwrap_or(start)
}

#[cfg(test)]
mod tests;
