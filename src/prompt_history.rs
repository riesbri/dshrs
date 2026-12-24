//! Prompts as history keeps them: the exact text and how the composer showed it.
use crate::{
    commands,
    composer::{self, Composer},
    display::is_terminal_control,
};
use std::ops::Range;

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

    /// One line for the prompt store.
    pub fn to_json(&self, cwd: &str) -> String {
        let mut line = serde_json::json!({"cwd": cwd, "text": self.text});
        if let Some(shape) = &self.shape {
            let blocks: Vec<_> = shape.blocks.iter().map(|b| [b.start, b.end]).collect();
            line["blocks"] = blocks.into();
            line["pasted"] = shape.pasted.into();
        }
        line.to_string()
    }

    /// A stored line, if it is a prompt of `cwd`.
    pub fn from_json(line: &[u8], cwd: &str) -> Option<Self> {
        let line: serde_json::Value = serde_json::from_slice(line).ok()?;
        let text = line["text"].as_str().filter(|text| !text.is_empty())?;
        if line["cwd"] != cwd {
            return None;
        }
        // The file can be damaged: a range must fit the text exactly, and none
        // may leave out text that the composer cannot draw.
        let mut at = 0;
        let blocks = line["blocks"].as_array().and_then(|blocks| {
            blocks
                .iter()
                .map(|block| {
                    let edge = |index: usize| usize::try_from(block[index].as_u64()?).ok();
                    let range = edge(0)?..edge(1)?;
                    let fits = !range.is_empty() && text.get(range.clone()).is_some();
                    let drawn = text.get(at..range.start).is_some_and(typeable);
                    at = range.end;
                    (fits && drawn).then_some(range)
                })
                .collect::<Option<Vec<_>>>()
        });
        let blocks = blocks.filter(|_| text.get(at..).is_some_and(typeable));
        Some(Self {
            text: text.to_owned(),
            shape: blocks.map(|blocks| Shape {
                blocks,
                pasted: line["pasted"] == true,
            }),
        })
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

/// Whether the composer could hold `text` outside a block. Typing allows more
/// than `displayable` does, such as the joiners some scripts need.
fn typeable(text: &str) -> bool {
    !text
        .replace("\r\n", "\n")
        .contains(|ch| !matches!(ch, '\n' | '\t') && is_terminal_control(ch))
}

/// Whether text of unknown origin can be shown in full: like a paste, but a
/// single-line command always has to stay readable.
fn shown_inline(text: &str) -> bool {
    composer::shown_inline(text)
        || commands::exact(text).is_some()
            && !text.contains(char::is_control)
            && composer::displayable(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_ranges_never_uncover_controls() {
        let mut draft = Composer::default();
        draft.paste_exact("see\r\n\tnow ");
        draft.insert('\u{200c}');
        draft.paste_collapsed("\u{1b}]0;x\u{7}\r\nend");
        draft.insert('!');
        let prompt = Prompt::of(&draft);
        let line = prompt.to_json("/a");
        let load = |line: &str| Prompt::from_json(line.as_bytes(), "/a").unwrap();
        assert_eq!(load(&line), prompt);

        let block = &draft.collapsed_pastes()[0];
        let stored = format!("[[{},{}]]", block.start, block.end);
        assert!(line.contains(&stored));
        let (start, end) = (block.start, block.end);
        for damaged in [
            "[]".to_owned(),
            format!("[[{},{end}]]", start + 1),
            format!("[[{start},{}]]", start + 5),
            // Between the CR and the LF of a break.
            format!("[[4,{end}]]"),
        ] {
            let prompt = load(&line.replace(&stored, &damaged));
            assert!(!prompt.is_known(), "{damaged}");
            let rows = prompt.compose().layout(80).rows;
            assert_eq!(rows, ["[Pasted text 1: 3 lines]"], "{damaged}");
        }
    }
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
