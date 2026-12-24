//! Prompts as history keeps them: the exact text and how the composer showed it.
use crate::{commands, composer::Composer};
use std::ops::Range;

/// A prompt whose origin is unknown comes back as a block when it is longer.
const INLINE_CHARS: usize = 800;
const INLINE_LINES: usize = 3;

/// What the composer knew about a prompt's text beyond its bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    /// Byte ranges shown as collapsed pastes.
    blocks: Vec<Range<usize>>,
    /// It holds pasted text, so it is sent byte for byte.
    pub pasted: bool,
}

impl Shape {
    pub fn of(draft: &Composer) -> Self {
        Self {
            blocks: draft.collapsed_pastes().to_vec(),
            pasted: draft.has_paste(),
        }
    }
}

/// One prompt history entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    text: String,
    /// `None` when only Harness's copy of the text is known.
    shape: Option<Shape>,
}

impl Prompt {
    pub fn new(text: String, shape: Shape) -> Self {
        Self {
            text,
            shape: Some(shape),
        }
    }

    pub fn of(draft: &Composer) -> Self {
        Self::new(draft.text().to_owned(), Shape::of(draft))
    }

    /// A prompt that Harness reports without saying what was pasted.
    pub fn unknown(text: String) -> Self {
        Self { text, shape: None }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_known(&self) -> bool {
        self.shape.is_some()
    }

    /// The prompt as it looked, with the caret at its end.
    pub fn compose(&self) -> Composer {
        match &self.shape {
            Some(shape) => Composer::restored(&self.text, &shape.blocks, shape.pasted),
            None if shown_inline(&self.text) => Composer::restored(&self.text, &[], true),
            None => {
                let whole = 0..self.text.len();
                Composer::restored(&self.text, std::slice::from_ref(&whole), true)
            }
        }
    }
}

/// Whether text of unknown origin can be shown in full: it must be drawable
/// as it is, and short unless it is a command, which has to stay readable.
fn shown_inline(text: &str) -> bool {
    let drawable = |line: &str| Composer::default().paste_exact(line);
    if commands::exact(text).is_some() {
        return drawable(text);
    }
    text.chars().nth(INLINE_CHARS).is_none()
        && text.split('\n').count() <= INLINE_LINES
        && text.split('\n').all(drawable)
}

/// The history entry being shown in place of the draft.
pub struct Browsing {
    /// Its number, which stays the same when older entries are dropped.
    pub entry: usize,
    /// The draft to return to.
    pub saved: Composer,
    /// Composer revision when it was shown; a later one means an edit.
    pub shown: u64,
    /// It already held edits when it was shown.
    pub edited: bool,
}

#[cfg(test)]
mod conversions {
    use super::Prompt;

    impl From<&str> for Prompt {
        fn from(text: &str) -> Self {
            Self::unknown(text.into())
        }
    }

    impl PartialEq<&str> for Prompt {
        fn eq(&self, other: &&str) -> bool {
            self.text == *other
        }
    }

    impl PartialEq<String> for Prompt {
        fn eq(&self, other: &String) -> bool {
            self.text == *other
        }
    }
}
