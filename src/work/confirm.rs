//! A stop or delete takes two presses of its key.

use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(3);
/// Quiet time before a second press counts where the terminal does not say
/// that a key was released: it may report a held key as many presses, the
/// second of them after up to half a second or more.
const TAP_GAP: Duration = Duration::from_millis(1_000);

#[derive(Debug, PartialEq, Eq)]
pub enum Press {
    Confirmed,
    /// The first press; `changed` when the item changed since an earlier one.
    Armed {
        changed: bool,
    },
    /// Perhaps the key is only being held.
    TooSoon,
}

#[derive(Debug)]
struct Armed {
    key: String,
    /// What the user reviewed, for an item that can change under its key.
    revision: Option<String>,
    expires: Instant,
}

#[derive(Debug, Default)]
pub struct Confirm {
    armed: Option<Armed>,
    /// The latest press, until the key is released.
    held: Option<Instant>,
}

impl Confirm {
    pub fn press(&mut self, key: &str, revision: Option<&str>, now: Instant) -> Press {
        let held = self.held.replace(now);
        if held.is_some_and(|last| now.saturating_duration_since(last) < TAP_GAP) {
            return Press::TooSoon;
        }
        let armed = self
            .armed
            .take()
            .filter(|armed| now < armed.expires && armed.key == key);
        let changed = match armed {
            Some(armed) if armed.revision.as_deref() == revision => return Press::Confirmed,
            armed => armed.is_some(),
        };
        self.armed = Some(Armed {
            key: key.to_owned(),
            revision: revision.map(str::to_owned),
            expires: now + WINDOW,
        });
        Press::Armed { changed }
    }

    /// The terminal reported the key's release: the next press is a new one.
    pub fn released(&mut self) {
        self.held = None;
    }

    pub fn cancel(&mut self) {
        *self = Self::default();
    }

    pub fn armed(&self, key: &str) -> bool {
        self.armed.as_ref().is_some_and(|armed| armed.key == key)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.armed.as_ref().map(|armed| armed.expires)
    }

    pub fn tick(&mut self, now: Instant) {
        self.armed.take_if(|armed| now >= armed.expires);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_deliberate_press_confirms_the_same_item_only() {
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut confirm = Confirm::default();
        assert_eq!(
            confirm.press("a", None, at(0)),
            Press::Armed { changed: false }
        );
        // A held key: repeats never confirm, however long it is held.
        for ms in (500..2_500).step_by(100) {
            assert_eq!(confirm.press("a", None, at(ms)), Press::TooSoon);
        }
        assert_eq!(
            confirm.press("a", None, at(3_400)),
            Press::Armed { changed: false }
        );
        assert_eq!(
            confirm.press("b", None, at(4_500)),
            Press::Armed { changed: false }
        );
        assert_eq!(confirm.press("b", None, at(5_600)), Press::Confirmed);
    }

    #[test]
    fn a_reported_release_makes_a_quick_second_press_deliberate() {
        let now = Instant::now();
        let mut confirm = Confirm::default();
        confirm.press("a", Some("1"), now);
        confirm.released();
        let next = now + Duration::from_millis(150);
        assert_eq!(confirm.press("a", Some("1"), next), Press::Confirmed);
        confirm.released();
        confirm.press("a", Some("1"), next);
        confirm.released();
        assert_eq!(
            confirm.press("a", Some("2"), next),
            Press::Armed { changed: true }
        );
        confirm.tick(next + WINDOW);
        assert!(!confirm.armed("a"));
    }
}
