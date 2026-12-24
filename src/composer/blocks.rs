//! Collapsed pastes ("blocks"): when a paste becomes one, editing one in
//! place, and keeping them across the external editor.

use super::{Composer, Edit, LIMIT, Paste, line_count};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// A paste stays inline up to this many characters and lines. A final
/// newline does not start another line.
const INLINE_CHARS: usize = 800;
const INLINE_LINES: usize = 3;

/// Whether the composer draws every character of `text` for what it is, so it
/// may sit in the draft outside a block. Line breaks (LF, CRLF) and tabs are;
/// other controls, a lone CR, bidi controls and marks that draw nothing are
/// not, except those that shape the glyph they belong to.
pub fn displayable(text: &str) -> bool {
    let plain = |byte: u8| byte == b'\n' || byte == b'\t' || (0x20..=0x7e).contains(&byte);
    text.bytes().all(plain)
        || text.graphemes(true).all(|grapheme| {
            if matches!(grapheme, "\n" | "\r\n" | "\t") {
                return true;
            }
            grapheme.width() > 0
                && grapheme.char_indices().all(|(at, ch)| match ch {
                    '\u{fe0e}' | '\u{fe0f}' => at > 0,
                    // Between two glyphs drawn as one, as in an emoji family.
                    '\u{200d}' => at + ch.len_utf8() < grapheme.len(),
                    // Fillers, variation selectors and tags: they can carry
                    // text nobody sees.
                    '\u{34f}'
                    | '\u{115f}'
                    | '\u{1160}'
                    | '\u{17b4}'
                    | '\u{17b5}'
                    | '\u{180b}'..='\u{180f}'
                    | '\u{200c}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{3164}'
                    | '\u{fe00}'..='\u{fe0d}'
                    | '\u{ffa0}'
                    | '\u{fff0}'..='\u{fffb}'
                    | '\u{e0000}'..='\u{e0fff}' => false,
                    ch if crate::display::is_unsafe(ch) => false,
                    // Combining marks draw on the character before them.
                    ch => at > 0 || ch.width().unwrap_or(0) > 0,
                })
        })
}

/// Whether a paste is small enough to sit in the draft as ordinary text.
fn short(text: &str) -> bool {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let body = body.strip_suffix('\r').unwrap_or(body);
    // At most four bytes a character: a huge paste is not counted.
    text.len() <= INLINE_CHARS * 4
        && text.chars().count() <= INLINE_CHARS
        && line_count(body) <= INLINE_LINES
}

/// Whether pasted `text` is shown in full rather than as a block.
pub fn shown_inline(text: &str) -> bool {
    short(text) && displayable(text)
}

impl Composer {
    /// Inserts pasted text byte for byte: inline when it is short and fully
    /// drawn, otherwise as one block. Pasting the text of the block right
    /// before the caret again opens that block instead. False when it does
    /// not fit.
    pub fn paste_text(&mut self, text: &str) -> bool {
        if let Some(id) = self.block_before_caret(text)
            && self.expand_block(id)
        {
            return true;
        }
        short(text) && self.paste_exact(text) || self.paste_collapsed(text)
    }

    fn block_before_caret(&self, text: &str) -> Option<usize> {
        let index = self
            .collapsed
            .iter()
            .position(|range| range.end == self.cursor)?;
        (self.text[self.collapsed[index].clone()] == *text).then(|| self.pastes[index].id)
    }

    /// The block nearest the caret, by its number; the one before the caret
    /// when two are equally near.
    pub fn nearest_block(&self) -> Option<usize> {
        self.collapsed
            .iter()
            .zip(&self.pastes)
            .min_by_key(|(range, _)| {
                if range.end <= self.cursor {
                    (self.cursor - range.end, 0)
                } else {
                    (range.start - self.cursor, 1)
                }
            })
            .map(|(_, paste)| paste.id)
    }

    /// A block's exact text.
    pub fn block(&self, id: usize) -> Option<&str> {
        let index = self.block_index(id)?;
        Some(&self.text[self.collapsed[index].clone()])
    }

    fn block_index(&self, id: usize) -> Option<usize> {
        self.pastes.iter().position(|paste| paste.id == id)
    }

    /// Replaces a block's text exactly, as one undoable edit. It stays
    /// collapsed under the same number; empty text removes it. False when
    /// there is no such block or the text does not fit.
    pub fn replace_block(&mut self, id: usize, text: &str) -> bool {
        let Some(index) = self.block_index(id) else {
            return false;
        };
        let range = self.collapsed[index].clone();
        if self.text[range.clone()] == *text {
            return true;
        }
        if self.text.len() - range.len() + text.len() > LIMIT {
            return false;
        }
        self.checkpoint(Edit::Other);
        let after = self.cursor >= range.end;
        let caret = self.cursor;
        if text.is_empty() {
            self.remove(range.start, range.end);
        } else {
            self.text.replace_range(range.clone(), text);
            for later in &mut self.collapsed[index + 1..] {
                *later =
                    later.start - range.len() + text.len()..later.end - range.len() + text.len();
            }
            self.collapsed[index].end = range.start + text.len();
            self.pastes[index].lines = line_count(text);
            self.revision += 1;
        }
        if after {
            self.cursor = caret - range.len() + text.len();
        }
        self.settle();
        self.goal = None;
        self.last_edit = None;
        true
    }

    /// Opens a block into ordinary draft text, as one undoable edit. False
    /// when its text cannot be drawn faithfully.
    pub fn expand_block(&mut self, id: usize) -> bool {
        let Some(index) = self.block_index(id) else {
            return false;
        };
        if !displayable(&self.text[self.collapsed[index].clone()]) {
            return false;
        }
        self.checkpoint(Edit::Other);
        self.collapsed.remove(index);
        self.pastes.remove(index);
        self.revision += 1;
        self.settle();
        self.goal = None;
        self.last_edit = None;
        true
    }

    /// Takes the whole draft back from an external editor, byte for byte, as
    /// one undoable edit; the caret goes to the end. A block whose text is
    /// unchanged stays a block, and so does the one that holds the only
    /// change. Lines that cannot be drawn faithfully become blocks. Returns
    /// false, leaving the draft alone, when the text exceeds the limit.
    pub fn replace_edited(&mut self, text: &str) -> bool {
        if text.len() > LIMIT {
            return false;
        }
        if text == self.text {
            return true;
        }
        let (old, new) = (self.text.as_str(), text);
        let before = common_prefix(old, new);
        let after = common_suffix(old, new);
        let mut kept: Vec<(Range<usize>, Paste)> = Vec::new();
        let mut moved = Vec::new();
        for (range, paste) in self.collapsed.iter().zip(&self.pastes) {
            let place = if range.end <= before {
                Some(range.clone())
            } else if old.len() - range.start <= after {
                let start = new.len() - (old.len() - range.start);
                Some(start..start + range.len())
            } else {
                None
            };
            match place.filter(|place| free(&kept, place)) {
                Some(place) => kept.push((place, *paste)),
                None => moved.push((range.clone(), *paste)),
            }
        }
        // One edit inside one block.
        if let [(range, paste)] = moved.as_slice() {
            let after = after.min(old.len().min(new.len()) - before);
            let tail = old.len() - range.end;
            if range.start <= before && tail <= after && (range.start < before || tail < after) {
                let (id, inner) = (paste.id, range.start..new.len() - tail);
                let done = self.replace_block(id, &new[inner]);
                self.cursor = self.text.len();
                return done;
            }
        }
        for (range, paste) in moved {
            let block = &old[range];
            if let (Some(_), Some(start)) = (only_match(old, block), only_match(new, block)) {
                let place = start..start + block.len();
                if free(&kept, &place) {
                    kept.push((place, paste));
                }
            }
        }
        kept.sort_by_key(|(range, _)| range.start);

        self.checkpoint(Edit::Other);
        let mut blocks: Vec<(Range<usize>, Paste)> = Vec::new();
        let mut at = 0;
        let end = std::iter::once((text.len()..text.len(), None));
        for (range, paste) in kept
            .into_iter()
            .map(|(range, paste)| (range, Some(paste)))
            .chain(end)
        {
            for hidden in hidden_lines(&text[at..range.start]) {
                self.next_paste_id += 1;
                let lines = line_count(&text[at..][hidden.clone()]);
                blocks.push((
                    at + hidden.start..at + hidden.end,
                    Paste {
                        id: self.next_paste_id,
                        lines,
                    },
                ));
            }
            at = range.end;
            blocks.extend(paste.map(|paste| (range, paste)));
        }
        self.has_paste |= !blocks.is_empty();
        (self.collapsed, self.pastes) = blocks.into_iter().unzip();
        text.clone_into(&mut self.text);
        self.cursor = self.text.len();
        self.revision += 1;
        self.goal = None;
        self.last_edit = None;
        true
    }
}

fn free(kept: &[(Range<usize>, Paste)], place: &Range<usize>) -> bool {
    kept.iter()
        .all(|(range, _)| range.end <= place.start || place.end <= range.start)
}

/// Where `part` occurs in `text`, if exactly once.
fn only_match(text: &str, part: &str) -> Option<usize> {
    let first = text.find(part)?;
    let next = first + part.chars().next()?.len_utf8();
    text[next..].find(part).is_none().then_some(first)
}

fn common_prefix(a: &str, b: &str) -> usize {
    let mut len = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    while !a.is_char_boundary(len) || !b.is_char_boundary(len) {
        len -= 1;
    }
    len
}

fn common_suffix(a: &str, b: &str) -> usize {
    let mut len = a
        .bytes()
        .rev()
        .zip(b.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !a.is_char_boundary(a.len() - len) || !b.is_char_boundary(b.len() - len) {
        len -= 1;
    }
    len
}

/// Runs of lines that cannot be drawn faithfully, without the line break
/// after each run.
fn hidden_lines(text: &str) -> Vec<Range<usize>> {
    if displayable(text) {
        return Vec::new();
    }
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    let mut joined = false;
    for line in text.split_inclusive('\n') {
        let body = line
            .strip_suffix("\r\n")
            .or(line.strip_suffix('\n'))
            .unwrap_or(line);
        let hidden = !displayable(body);
        if hidden {
            match runs.last_mut().filter(|_| joined) {
                Some(run) => run.end = at + body.len(),
                None => runs.push(at..at + body.len()),
            }
        }
        joined = hidden;
        at += line.len();
    }
    runs
}
