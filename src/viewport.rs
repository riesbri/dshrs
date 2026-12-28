//! The transcript viewport. Four things are kept apart:
//!
//! - **intent**: what the user asked to see: the live tail, or a fixed row;
//! - **displayed**: the (fractional) top row actually drawn last frame;
//! - **animation**: an optional glide from one displayed position to the intent;
//! - **geometry**: the wrap width, page height and transcript length last drawn.
//!
//! Page-sized navigation glides. The wheel moves its first row at once and
//! paces a burst of reports over the next frames (one row per report by
//! default: the terminal already scales reports to the gesture). Single rows
//! and Escape move at once, and anything the user did not ask for — new output, a reflow, a
//! resize, a cleared transcript, a tool jump — cancels a glide and snaps.
//! Every time-dependent method takes `now`, so tests drive a fake clock.
use std::time::{Duration, Instant};

/// Set to `0`, `false`, `off` or `no` to move pages at once, without a glide.
pub const SMOOTH_SCROLL_ENV: &str = "DSHRS_SMOOTH_SCROLL";

/// Whether an environment value leaves page glides on.
pub fn smooth_from_env(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// How long a page-sized move takes to settle.
pub const GLIDE: Duration = Duration::from_millis(120);
/// A glide never animates across more than this many pages; farther jumps
/// start this close to their target so the motion stays legible.
const GLIDE_PAGES: f64 = 2.0;
/// Time between the steps of a paced wheel burst.
const WHEEL_STEP: Duration = Duration::from_millis(8);
/// Each step covers this fraction of what is left, at least one row, so a
/// fast flick lags the finger by a few steps at most.
const WHEEL_SHARE: usize = 3;
/// After Escape returns to the tail, another Escape this soon is absorbed,
/// so a double press cannot also interrupt the agent or clear the draft.
pub const ESCAPE_GUARD: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Follow the live tail as output arrives.
    Tail,
    /// Keep this row at the top.
    Row(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Wrap width of transcript rows.
    pub width: usize,
    /// Rows visible at once.
    pub page: usize,
    /// Rows in the whole transcript, including provisional output.
    pub total: usize,
}

impl Geometry {
    /// The top row that shows the live tail.
    pub fn bottom(&self) -> usize {
        self.total.saturating_sub(self.page)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Instant,
    Glide,
}

#[derive(Clone, Copy, Debug)]
enum Animation {
    Glide {
        from: f64,
        started: Instant,
    },
    /// Rows of a wheel burst still to show, the next ones at `next`.
    Wheel {
        next: Instant,
    },
}

#[derive(Debug)]
pub struct Viewport {
    intent: Intent,
    displayed: f64,
    /// A selection owns the drawn position without changing follow intent.
    held_top: Option<usize>,
    /// An active find match owns the fixed row, even on the last page.
    find_pinned: bool,
    /// Find still owns the viewport even while its current match cannot be
    /// drawn (for example, an expanded diff exhausted the call's row budget).
    find_owned: bool,
    animation: Option<Animation>,
    geometry: Option<Geometry>,
    smooth: bool,
    /// Rows per wheel report (`/settings`).
    pub wheel_rows: u8,
    /// When Escape last returned to the tail.
    escaped: Option<Instant>,
    /// The Escape key now held down was consumed here, so its reported
    /// auto-repeats are too, however late the first one comes. Cleared by
    /// its release or by the next fresh press.
    escape_held: bool,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            intent: Intent::Tail,
            displayed: 0.0,
            held_top: None,
            find_pinned: false,
            find_owned: false,
            animation: None,
            geometry: None,
            smooth: true,
            wheel_rows: 1,
            escaped: None,
            escape_held: false,
        }
    }
}

impl Viewport {
    /// Takes over the user's scroll settings.
    pub fn set_scrolling_like(&mut self, other: &Self) {
        self.wheel_rows = other.wheel_rows;
        self.set_smooth(other.smooth);
    }

    /// Turns page glides off (they move at once instead).
    pub fn set_smooth(&mut self, smooth: bool) {
        self.smooth = smooth;
        if !smooth {
            self.animation = None;
        }
    }

    #[cfg(test)]
    pub fn intent(&self) -> Intent {
        self.intent
    }

    fn bottom(&self) -> usize {
        self.geometry.map_or(0, |geometry| geometry.bottom())
    }

    /// The top row drawn last frame.
    pub fn displayed_top(&self) -> usize {
        let row = self.displayed.round().max(0.0) as usize;
        if self.held_top.is_some() {
            row
        } else {
            row.min(self.bottom())
        }
    }

    /// Rows below the drawn viewport. Zero at the live tail.
    pub fn hidden_below(&self) -> usize {
        self.bottom().saturating_sub(self.displayed_top())
    }

    /// The screen shows history rather than the live tail. Visual cues
    /// follow what is drawn, so they track a glide as it moves.
    pub fn showing_history(&self) -> bool {
        self.hidden_below() > 0
    }

    /// Either the intent or what is drawn is away from the live tail.
    pub fn away_from_tail(&self) -> bool {
        self.intent != Intent::Tail || self.showing_history()
    }

    /// The view follows the live tail (no fixed reading row or held selection).
    pub fn following_tail(&self) -> bool {
        self.intent == Intent::Tail && self.held_top.is_none()
    }

    /// The fixed reading row, if the viewport is holding one.
    pub fn fixed_row(&self) -> Option<usize> {
        self.held_top.or(match self.intent {
            Intent::Row(row) => Some(row),
            Intent::Tail => None,
        })
    }

    pub fn animating(&self) -> bool {
        match (self.animation, self.geometry) {
            // Once its rows are shown it only paces the next report.
            (Some(Animation::Wheel { .. }), Some(geometry)) => {
                self.displayed_top() != self.target(geometry)
            }
            (animation, _) => animation.is_some(),
        }
    }

    /// An active find match currently owns the fixed reading row.
    pub fn find_pinned(&self) -> bool {
        self.find_pinned
    }

    /// Find has not been released by explicit navigation or selection, even
    /// if its match is temporarily absent from the rendered transcript.
    pub fn find_owned(&self) -> bool {
        self.find_owned
    }

    fn clear_find_ownership(&mut self) {
        self.find_pinned = false;
        self.find_owned = false;
    }

    /// Whether `geometry` changed the wrap width or page height since the
    /// last layout the viewport saw.
    pub fn layout_changed(&self, geometry: Geometry) -> bool {
        self.geometry
            .is_some_and(|last| last.width != geometry.width || last.page != geometry.page)
    }

    /// Changes the intent; a glide starts from what is on screen now.
    fn set(&mut self, intent: Intent, motion: Motion, now: Instant) {
        self.clear_find_ownership();
        let intent = match (intent, self.geometry) {
            (Intent::Row(row), Some(geometry)) if row >= geometry.bottom() => Intent::Tail,
            _ => intent,
        };
        let changed = intent != self.intent;
        self.intent = intent;
        self.animation = match (motion, self.geometry) {
            (Motion::Glide, Some(geometry)) if self.smooth && changed => {
                let target = self.target(geometry) as f64;
                let cap = geometry.page.max(1) as f64 * GLIDE_PAGES;
                Some(Animation::Glide {
                    from: self.displayed.clamp(target - cap, target + cap),
                    started: now,
                })
            }
            // Re-asking for the same place keeps a glide in flight.
            (Motion::Glide, _) if !changed => self.animation,
            _ => None,
        };
    }

    fn target(&self, geometry: Geometry) -> usize {
        match self.intent {
            Intent::Tail => geometry.bottom(),
            Intent::Row(row) => row.min(geometry.bottom()),
        }
    }

    /// Moves by `delta` rows from the intent (not from a glide in flight),
    /// so repeated presses accumulate predictably.
    pub fn scroll_by(&mut self, delta: isize, motion: Motion, now: Instant) {
        let bottom = self.bottom();
        if let Some(top) = &mut self.held_top {
            // The page can grow when chrome below the transcript disappears.
            // Do not jump up to the new bottom just because the page now
            // extends past it.
            *top = top.saturating_add_signed(delta).min(bottom.max(*top));
            // Edge scrolling is deliberate browsing. Relative navigation
            // after the hold should continue here, not at the pre-drag tail.
            self.intent = Intent::Row(*top);
            self.clear_find_ownership();
            return;
        }
        let current = match self.intent {
            Intent::Tail => bottom,
            Intent::Row(row) => row.min(bottom),
        };
        let next = current.saturating_add_signed(delta).min(bottom);
        self.set(
            if next >= bottom {
                Intent::Tail
            } else {
                Intent::Row(next)
            },
            motion,
            now,
        );
    }

    /// PageUp (`-1`) or PageDown (`1`): one page less a row of overlap.
    pub fn page(&mut self, pages: isize, now: Instant) {
        let page = self.geometry.map_or(2, |geometry| geometry.page).max(2) - 1;
        let page = isize::try_from(page).unwrap_or(isize::MAX);
        self.scroll_by(pages.saturating_mul(page), Motion::Glide, now);
    }

    /// Ctrl+Home.
    pub fn top(&mut self, now: Instant) {
        self.set(Intent::Row(0), Motion::Glide, now);
    }

    /// Ctrl+End.
    pub fn end(&mut self, now: Instant) {
        self.set(Intent::Tail, Motion::Glide, now);
    }

    /// One wheel report: `wheel_rows` rows. Reports that arrive together (a
    /// mouse notch, a fast flick) are shown over consecutive frames instead
    /// of as one jump; one that arrives alone moves at once. Terminals already scale reports
    /// to the gesture: Ghostty, for one, sends three per mouse notch and one
    /// per row of trackpad travel, including the system's acceleration and
    /// momentum. Scaling them again made content outrun the finger.
    pub fn wheel(&mut self, down: bool, now: Instant) {
        let next = match self.animation {
            Some(Animation::Wheel { next }) => next,
            _ => now,
        };
        // A glide in flight stops where it is drawn; the wheel goes on there.
        if let (Some(Animation::Glide { .. }), Intent::Row(_), None) =
            (self.animation, self.intent, self.held_top)
        {
            self.intent = Intent::Row(self.displayed_top());
        }
        let rows = isize::from(self.wheel_rows.max(1));
        self.scroll_by(if down { rows } else { -rows }, Motion::Instant, now);
        if self.smooth && self.held_top.is_none() && self.geometry.is_some() {
            self.animation = Some(Animation::Wheel { next });
        }
    }

    /// Escape. True when the viewport used it: returning to the tail (at
    /// once, finishing any glide), absorbing a press within `ESCAPE_GUARD`
    /// of that, or absorbing an auto-repeat (`repeat`, where the terminal
    /// reports repeats) of a press it consumed, until that press is released.
    /// Terminals that report repeats as presses rely on the guard alone.
    pub fn escape(&mut self, now: Instant, repeat: bool) -> bool {
        let guarded = self
            .escaped
            .is_some_and(|at| now.saturating_duration_since(at) < ESCAPE_GUARD);
        // A held selection Escape takes precedence even while reading history.
        // Legacy terminals may report that repeat as another ordinary press.
        if self.escape_held && (repeat || guarded) {
            return true;
        }
        if self.away_from_tail() {
            self.follow_tail();
            self.displayed = self.bottom() as f64;
            self.escaped = Some(now);
            self.escape_held = true;
            return true;
        }
        if !repeat {
            // A fresh press owns its repeats only if it was consumed here.
            self.escape_held = guarded;
        }
        guarded
    }

    /// The Escape key was released; its press no longer owns anything.
    pub fn escape_released(&mut self) {
        self.escape_held = false;
    }

    /// Escape was consumed by selection instead of the viewport. Keep the
    /// same ownership semantics so its repeats and release cannot fall
    /// through to interrupt, clear or answer a later prompt.
    pub fn claim_escape(&mut self, now: Instant) {
        self.escaped = Some(now);
        self.escape_held = true;
    }

    /// Pin the last drawn row, even at the tail. A browsing glide stops at
    /// its drawn position; a follower resumes following after a plain click.
    /// Starting a selection counts as browsing away from an active find pin.
    pub fn freeze(&mut self) {
        let top = self.displayed_top();
        if self.held_top.is_none() && matches!(self.intent, Intent::Row(_)) {
            self.intent = Intent::Row(top);
        }
        self.held_top = Some(top);
        self.clear_find_ownership();
        self.animation = None;
    }

    pub fn thaw(&mut self) {
        self.held_top = None;
    }

    /// The top `rows` of the last layout were removed: the bounded transcript
    /// evicted its oldest cells. Keep the same content in view: a fixed row,
    /// the drawn position and a glide in flight all move up with their
    /// content, and the stored geometry shrinks with it so this is not taken
    /// for a shrinking transcript. If the anchored content itself was
    /// evicted, the view lands on the oldest row left.
    pub fn shift_up(&mut self, rows: usize) {
        if rows == 0 {
            return;
        }
        if let Intent::Row(row) = self.intent {
            self.intent = Intent::Row(row.saturating_sub(rows));
        }
        if let Some(top) = &mut self.held_top {
            *top = top.saturating_sub(rows);
        }
        let delta = rows as f64;
        self.displayed = (self.displayed - delta).max(0.0);
        if let Some(Animation::Glide { from, .. }) = &mut self.animation {
            *from = (*from - delta).max(0.0);
        }
        if let Some(geometry) = &mut self.geometry {
            geometry.total = geometry.total.saturating_sub(rows);
        }
    }

    /// The content above a fixed row changed shape (eviction refolded it):
    /// move the fixed row, and what is drawn, to where `to` says their
    /// content is now in `geometry`, the layout about to be drawn. Snaps.
    /// Following the tail, or a held selection, needs nothing.
    pub fn relocate(&mut self, to: impl Fn(usize) -> usize, geometry: Geometry) {
        if self.held_top.is_some() {
            return;
        }
        if let Intent::Row(row) = self.intent {
            let row = to(row);
            let bottom = geometry.bottom();
            self.intent = if self.find_owned {
                Intent::Row(row.min(bottom))
            } else if row >= bottom {
                Intent::Tail
            } else {
                Intent::Row(row)
            };
            self.displayed = to(self.displayed.round().max(0.0) as usize) as f64;
            self.animation = None;
            self.geometry = Some(geometry);
        }
    }

    /// Show the live tail now. For output the user caused and for resets.
    pub fn follow_tail(&mut self) {
        if self.held_top.is_none() {
            self.intent = Intent::Tail;
            self.clear_find_ownership();
            self.animation = None;
        }
    }

    /// Put `row` at the top now (a tool jump, for example). `row` is counted
    /// in `geometry`, the layout about to be drawn, so a reflow in the same
    /// frame does not rescale it.
    pub fn jump_to(&mut self, row: usize, geometry: Geometry) {
        self.intent = if row >= geometry.bottom() {
            Intent::Tail
        } else {
            Intent::Row(row)
        };
        self.clear_find_ownership();
        self.animation = None;
        self.geometry = Some(geometry);
    }

    /// Put `row` at the top for a relayout anchor. An active find keeps
    /// ownership of the fixed row, including on the last page; explicit
    /// jumps (`jump_to`) still release it.
    pub fn jump_anchor(&mut self, row: usize, geometry: Geometry) {
        self.intent = if self.find_owned {
            Intent::Row(row.min(geometry.bottom()))
        } else if row >= geometry.bottom() {
            Intent::Tail
        } else {
            Intent::Row(row)
        };
        self.animation = None;
        self.geometry = Some(geometry);
    }

    /// Pin `row` for the active find match, even on the last page. New
    /// output keeps this top row instead of following the tail; explicit
    /// navigation releases the pin.
    pub fn pin_find(&mut self, row: usize, geometry: Geometry) {
        self.intent = Intent::Row(row.min(geometry.bottom()));
        self.find_pinned = true;
        self.find_owned = true;
        self.animation = None;
        self.geometry = Some(geometry);
    }

    /// Find owns the viewport even though its match is temporarily not drawn;
    /// leave the current intent alone until the match becomes reachable.
    pub fn claim_find(&mut self) {
        self.find_owned = true;
    }

    /// Reclaim the fixed row for find after an inline click toggles a target
    /// (the press froze the viewport transiently). Ordinary selection release
    /// never resurrects a pin.
    pub fn resume_find_pin(&mut self) {
        self.find_owned = true;
        if matches!(self.intent, Intent::Row(_)) {
            self.find_pinned = true;
        }
    }

    /// Release find's claim on the viewport without moving it.
    pub fn release_find_pin(&mut self) {
        self.clear_find_ownership();
    }

    /// Lays out one frame and returns the top row to draw.
    pub fn frame(&mut self, geometry: Geometry, now: Instant) -> usize {
        if let Some(top) = self.held_top {
            self.geometry = Some(geometry);
            self.displayed = top as f64;
            return top;
        }
        if let Some(last) = self.geometry {
            if last.width != geometry.width {
                // Rows reflowed: keep roughly the same place in the text.
                if let Intent::Row(row) = self.intent
                    && last.total > 0
                {
                    let row = (row as u128 * geometry.total as u128 / last.total as u128) as usize;
                    self.intent = Intent::Row(row);
                }
                self.animation = None;
            } else if last.page != geometry.page || geometry.total < last.total {
                // A resize or a shrinking transcript invalidates the path.
                self.animation = None;
            } else if self.intent == Intent::Tail && geometry.total != last.total {
                // Output while gliding to the tail: catch up instead of lagging.
                self.animation = None;
            }
        }
        let bottom = geometry.bottom();
        if let Intent::Row(row) = self.intent {
            if self.find_owned {
                // Find keeps its place across relayouts even when its match is
                // temporarily absent; clamp instead of falling back to tail.
                if row > bottom {
                    self.intent = Intent::Row(bottom);
                }
            } else if row >= bottom {
                self.intent = Intent::Tail;
                self.clear_find_ownership();
            }
        }
        self.geometry = Some(geometry);
        let target = self.target(geometry) as f64;
        let shown = match self.animation {
            Some(Animation::Wheel { mut next }) => {
                let mut shown = self.displayed.round();
                while next <= now && shown != target {
                    let left = (target - shown).abs();
                    let step = (left / WHEEL_SHARE as f64).ceil();
                    shown += step.copysign(target - shown);
                    next += WHEEL_STEP;
                }
                // A pause between reports does not bank steps for later.
                self.animation = Some(Animation::Wheel {
                    next: next.max(now),
                });
                if shown == target && next <= now {
                    self.animation = None;
                }
                shown
            }
            Some(Animation::Glide { from, started }) => {
                let progress =
                    now.saturating_duration_since(started).as_secs_f64() / GLIDE.as_secs_f64();
                if progress >= 1.0 {
                    self.animation = None;
                    target
                } else {
                    // Ease-out cubic: quick to respond, gentle to land.
                    let eased = 1.0 - (1.0 - progress).powi(3);
                    from + (target - from) * eased
                }
            }
            None => target,
        };
        self.displayed = shown.clamp(0.0, bottom as f64);
        self.displayed_top()
    }
}

#[cfg(test)]
mod tests;
