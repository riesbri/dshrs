//! Editing keys, shared by the prompt and the paste editor. They act on a
//! draft and its kills; what a key means beyond that stays with the caller.

use super::{Composer, KillRing};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::ops::Range;

/// macOS Command and its kin. Terminals that report them pass on the chords
/// they do not use themselves.
pub const COMMAND: KeyModifiers = KeyModifiers::SUPER
    .union(KeyModifiers::HYPER)
    .union(KeyModifiers::META);

/// What is left for the caller after an editing key.
#[derive(Debug, PartialEq, Eq)]
pub enum Edited {
    Done,
    /// Nothing: not an editing key.
    Ignored,
    /// Nothing was inserted, for this reason.
    Refused(&'static str),
    /// Up on the first row, or Down on the last.
    Above,
    Below,
    Undo,
    Redo,
}

/// What is left for the caller after a key on selected text.
#[derive(Debug, PartialEq, Eq)]
pub enum Replaced {
    Done,
    /// Nothing was inserted, for this reason.
    Refused(&'static str),
    /// The text to put on the clipboard.
    Cut(String),
    /// Paste the clipboard over this range.
    Paste(Range<usize>),
}

/// Ctrl or Cmd with `letter`; Cmd arrives only where the terminal passes it on.
pub fn chord(key: KeyEvent, letter: char) -> bool {
    key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && matches!(key.code, KeyCode::Char(ch) if ch.eq_ignore_ascii_case(&letter))
}

impl KillRing {
    /// Ends the run of kills unless `key` can continue it.
    pub fn before(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let command = key.modifiers.intersects(COMMAND);
        let continues = match key.code {
            KeyCode::Backspace => alt || control || command,
            KeyCode::Delete => alt || control,
            KeyCode::Char('w' | 'u' | 'k') => control,
            KeyCode::Char('d') => alt,
            KeyCode::Char('y') => alt || control,
            _ => false,
        };
        if !continues {
            self.interrupt();
        }
    }
}

impl Composer {
    /// Edits or moves in a draft drawn `width` columns wide.
    pub fn edit_key(&mut self, kills: &mut KillRing, key: KeyEvent, width: usize) -> Edited {
        kills.before(key);
        if key.modifiers.intersects(COMMAND) {
            return self.command_key(kills, key);
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Enter => self.insert('\n'),
            KeyCode::Char('j') if control => self.insert('\n'),
            KeyCode::Char('y') if control => {
                if let Err(reason) = kills.yank(self) {
                    return Edited::Refused(reason);
                }
            }
            KeyCode::Char('y') if alt => {
                if let Err(reason) = kills.cycle(self) {
                    return Edited::Refused(reason);
                }
            }
            KeyCode::Char('/') if alt => return Edited::Redo,
            KeyCode::Char('z' | 'Z') if control && shift => return Edited::Redo,
            // Ctrl-_ and Ctrl-/ arrive as Ctrl-7 without the Kitty protocol,
            // and Ctrl-_ as Ctrl-Shift-- with it on many layouts.
            KeyCode::Char('_' | '7' | '/') if control => return Edited::Undo,
            KeyCode::Char('-') if control && shift => return Edited::Undo,
            KeyCode::Up if !self.up(width) => return Edited::Above,
            KeyCode::Down if !self.down(width) => return Edited::Below,
            KeyCode::Up | KeyCode::Down => {}
            KeyCode::Left if control || alt => self.word_left(),
            KeyCode::Right if control || alt => self.word_right(),
            KeyCode::Char('b') if alt => self.word_left(),
            KeyCode::Char('f') if alt => self.word_right(),
            KeyCode::Left => self.left(),
            KeyCode::Right => self.right(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            KeyCode::Char('a') if control => self.home(),
            KeyCode::Char('e') if control => self.end(),
            KeyCode::Char('w') if control => kills.kill(self, true, Self::delete_word),
            KeyCode::Backspace if alt || control => {
                kills.kill(self, true, Self::delete_word_left);
            }
            KeyCode::Char('d') if alt => kills.kill(self, false, Self::delete_word_right),
            KeyCode::Delete if alt || control => {
                kills.kill(self, false, Self::delete_word_right);
            }
            KeyCode::Char('u') if control => kills.kill(self, true, Self::kill_line_start),
            KeyCode::Char('k') if control => kills.kill(self, false, Self::kill_line_end),
            KeyCode::Delete => self.delete(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Char(ch) if !control && !alt => self.insert(ch),
            _ => return Edited::Ignored,
        }
        Edited::Done
    }

    /// A Command chord: macOS's own editing keys, or nothing.
    fn command_key(&mut self, kills: &mut KillRing, key: KeyEvent) -> Edited {
        match key.code {
            KeyCode::Backspace => kills.kill(self, true, Self::kill_line_start),
            KeyCode::Left => self.home(),
            KeyCode::Right => self.end(),
            KeyCode::Char('z' | 'Z') if key.modifiers.contains(KeyModifiers::SHIFT) => {
                return Edited::Redo;
            }
            KeyCode::Char('z') => return Edited::Undo,
            _ => return Edited::Ignored,
        }
        Edited::Done
    }

    /// A key that edits the selected `range`. `None` when the key only drops
    /// the selection and then keeps its own meaning.
    pub fn selection_key(
        &mut self,
        kills: &mut KillRing,
        range: Range<usize>,
        key: KeyEvent,
    ) -> Option<Replaced> {
        let modifiers = key.modifiers;
        let control = modifiers.contains(KeyModifiers::CONTROL);
        let plain = !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | COMMAND);
        match key.code {
            _ if chord(key, 'x') => {
                let text = self.text().get(range.clone())?.to_owned();
                self.replace_range(range, |_| true);
                return Some(Replaced::Cut(text));
            }
            KeyCode::Backspace | KeyCode::Delete => {
                self.replace_range(range, |_| true);
            }
            KeyCode::Char('d') if control => {
                self.replace_range(range, |_| true);
            }
            KeyCode::Enter
                if modifiers.intersects(
                    KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL,
                ) =>
            {
                self.type_over(range, '\n');
            }
            KeyCode::Char('j') if control => self.type_over(range, '\n'),
            KeyCode::Char('y') if control && !kills.is_empty() => {
                let mut yanked = Ok(());
                self.replace_range(range, |draft| {
                    yanked = kills.yank(draft);
                    yanked.is_ok()
                });
                if let Err(reason) = yanked {
                    return Some(Replaced::Refused(reason));
                }
            }
            KeyCode::Char(ch) if plain => self.type_over(range, ch),
            KeyCode::Char('v') if control => return Some(Replaced::Paste(range)),
            _ => return None,
        }
        Some(Replaced::Done)
    }

    pub fn type_over(&mut self, range: Range<usize>, ch: char) {
        self.replace_range(range, |draft| {
            let before = draft.text().len();
            draft.insert(ch);
            draft.text().len() > before
        });
    }
}
