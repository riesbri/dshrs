//! Text removed by the word and line kills: Ctrl-Y puts it back and Alt-Y
//! swaps it for an older one.

use super::{Composer, LIMIT, Paste, displayable};
use std::ops::Range;

/// Older kills are dropped beyond this many, or this much text. The newest
/// is always kept.
const KILLS: usize = 32;
const KILL_BYTES: usize = 4 * 1024 * 1024;

/// A stretch of draft with the collapsed pastes it held, relative to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Killed {
    text: String,
    blocks: Vec<(Range<usize>, Paste)>,
    /// It came from a draft with pasted text, which is sent byte for byte.
    pasted: bool,
}

impl Killed {
    /// Joins what was removed `before` (or after) this text.
    fn join(&mut self, other: Self, before: bool) {
        let (first, second) = if before {
            (other, std::mem::take(self))
        } else {
            (std::mem::take(self), other)
        };
        let offset = first.text.len();
        *self = first;
        self.pasted |= second.pasted;
        self.text.push_str(&second.text);
        self.blocks.extend(
            second
                .blocks
                .into_iter()
                .map(|(range, paste)| (range.start + offset..range.end + offset, paste)),
        );
    }
}

/// What the previous key did, for keys that continue it. The revision and
/// caret tell whether the draft is still as that key left it.
#[derive(Clone, Default, PartialEq, Eq)]
enum Last {
    #[default]
    Other,
    Kill(u64, usize),
    /// The yanked range and the entry it came from.
    Yank(u64, usize, Range<usize>, usize),
}

/// The recent kills, oldest first.
#[derive(Default)]
pub struct KillRing {
    entries: Vec<Killed>,
    last: Last,
}

impl KillRing {
    /// A key that neither kills nor yanks ends the run of kills.
    pub fn interrupt(&mut self) {
        self.last = Last::Other;
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Kills with `cut`. Kills in a row become one entry, in reading order:
    /// `backward` ones go in front.
    pub fn kill(
        &mut self,
        draft: &mut Composer,
        backward: bool,
        cut: impl FnOnce(&mut Composer) -> Killed,
    ) {
        let joins = self.last == Last::Kill(draft.revision, draft.cursor);
        let killed = cut(draft);
        if killed.text.is_empty() {
            return;
        }
        match self.entries.last_mut().filter(|_| joins) {
            Some(newest) => newest.join(killed, backward),
            None => self.entries.push(killed),
        }
        let mut bytes: usize = self.entries.iter().map(|entry| entry.text.len()).sum();
        while self.entries.len() > KILLS || (bytes > KILL_BYTES && self.entries.len() > 1) {
            bytes -= self.entries.remove(0).text.len();
        }
        self.last = Last::Kill(draft.revision, draft.cursor);
    }

    /// Puts the newest kill back, or says why it cannot go there.
    pub fn yank(&mut self, draft: &mut Composer) -> Result<(), &'static str> {
        let Some(index) = self.entries.len().checked_sub(1) else {
            return Ok(());
        };
        let at = draft.cursor;
        self.put(draft, at..at, index)
    }

    /// Swaps what was just yanked for the kill before it, from the oldest
    /// back to the newest, passing over any that cannot go there. Does nothing
    /// unless a yank came right before.
    pub fn cycle(&mut self, draft: &mut Composer) -> Result<(), &'static str> {
        let Last::Yank(revision, caret, range, index) = self.last.clone() else {
            return Ok(());
        };
        if (revision, caret) != (draft.revision, draft.cursor) {
            return Ok(());
        }
        let mut refused = Ok(());
        for older in (0..index)
            .rev()
            .chain((index + 1..self.entries.len()).rev())
        {
            refused = self.put(draft, range.clone(), older);
            if refused.is_ok() {
                break;
            }
        }
        refused
    }

    fn put(
        &mut self,
        draft: &mut Composer,
        range: Range<usize>,
        index: usize,
    ) -> Result<(), &'static str> {
        let range = draft.put_killed(range, &self.entries[index])?;
        self.last = Last::Yank(draft.revision, draft.cursor, range, index);
        Ok(())
    }
}

impl Composer {
    /// Removes a range that cuts no collapsed paste and leaves the caret there.
    pub(super) fn cut(&mut self, range: Range<usize>) -> Killed {
        if range.is_empty() {
            return Killed::default();
        }
        self.checkpoint(super::Edit::Other);
        let killed = Killed {
            text: self.text[range.clone()].to_owned(),
            pasted: self.has_paste,
            blocks: self
                .collapsed
                .iter()
                .zip(&self.pastes)
                .filter(|(block, _)| range.start <= block.start && block.end <= range.end)
                .map(|(block, paste)| (block.start - range.start..block.end - range.start, *paste))
                .collect(),
        };
        self.remove(range.start, range.end);
        self.cursor = range.start;
        self.settle();
        self.last_edit = None;
        killed
    }

    /// Replaces `range` with killed text and its blocks as one undoable edit.
    /// Returns where it went, or why it did not.
    fn put_killed(
        &mut self,
        range: Range<usize>,
        killed: &Killed,
    ) -> Result<Range<usize>, &'static str> {
        let length = self.text.len() - range.len() + killed.text.len();
        if length > LIMIT {
            return Err("Not pasted: the prompt is at its limit");
        }
        let blocks = match self.plain_limit {
            Some(limit) if length > limit => {
                return Err("Not pasted: too large to edit here");
            }
            Some(_) if !killed.blocks.is_empty() && !displayable(&killed.text) => {
                return Err("Not pasted: it has characters that cannot be shown here");
            }
            Some(_) => &[],
            None => killed.blocks.as_slice(),
        };
        self.checkpoint(super::Edit::Other);
        self.remove(range.start, range.end);
        self.cursor = range.start;
        self.insert_text(&killed.text);
        let start = range.start;
        let index = self.collapsed.partition_point(|block| block.start < start);
        for (offset, (block, paste)) in blocks.iter().enumerate() {
            let id = self.free_id(paste.id);
            self.collapsed
                .insert(index + offset, block.start + start..block.end + start);
            self.pastes.insert(index + offset, Paste { id, ..*paste });
        }
        self.has_paste |= killed.pasted;
        self.settle();
        self.last_edit = None;
        Ok(start..start + killed.text.len())
    }

    /// `id` again when no block has it now, otherwise the next one.
    fn free_id(&mut self, id: usize) -> usize {
        if self.pastes.iter().any(|paste| paste.id == id) {
            self.next_paste_id += 1;
            self.next_paste_id
        } else {
            self.next_paste_id = self.next_paste_id.max(id);
            id
        }
    }
}
