//! Presentation-only token formatting and footer counter interpolation.
//!
//! Counts here use two compact forms. [`compact`] is `1.2k`/`1.2M` for the
//! footer input counter and the Work dashboard; [`context`] keeps the same
//! thousands form but two decimals for millions (`1.23M`) in `/context` and
//! `/usage`. The footer output counter instead shows exact digits below one
//! million and uses [`millions`] above it. The custom-provider editor keeps
//! its own exact-multiple formatter for model limits.
//!
//! Harness reports usage at discrete points, so the authoritative cumulative
//! output total jumps. Drawing that total directly makes the footer look
//! frozen and then suddenly step. The displayed count instead catches up over
//! a short, time-based ease-out while the next confirmed totals retarget it
//! from where it is already drawn. It never invents or projects tokens:
//! `target` is always a total Harness confirmed, and usage accounting never
//! reads `shown`.
//!
//! Every time-dependent method takes `now`, so tests drive a fake clock.

use std::time::{Duration, Instant};

/// How long the displayed counter takes to reach a newly confirmed total.
pub const CATCH_UP: Duration = Duration::from_millis(200);
/// Frame interval while catching up. Only this animation uses it; the rest of
/// the screen keeps the event loop's normal cadence.
pub const FRAME: Duration = Duration::from_millis(16);

/// `1234` → `1.2k`, `1234567` → `1.2M`.
pub fn compact(count: u64) -> String {
    scaled(count, 1)
}

/// `/context` and `/usage`: `1234` → `1.2k`, `1234567` → `1.23M`.
pub fn context(count: u64) -> String {
    scaled(count, 2)
}

/// Any count in one-decimal millions (`1.2M`). The footer's output counter
/// formats its animated shown value through this once its confirmed target
/// reaches one million, so the notation cannot switch mid-catch-up.
pub(crate) fn millions(count: u64) -> String {
    millions_with(count, 1)
}

/// Exact digits below one thousand, one-decimal thousands below one million,
/// and millions with the caller's precision at or above one million.
fn scaled(count: u64, million_decimals: usize) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..1_000_000 => format!("{:.1}k", count as f64 / 1e3),
        _ => millions_with(count, million_decimals),
    }
}

fn millions_with(count: u64, decimals: usize) -> String {
    format!("{:.precision$}M", count as f64 / 1e6, precision = decimals)
}

/// What the footer shows for cumulative confirmed output. The authoritative
/// total remains `App::usage.1`; this type owns only presentation.
#[derive(Debug, Default)]
pub struct TokenDisplay {
    /// The integer the footer draws now.
    shown: u64,
    /// The latest confirmed total, which the animation approaches.
    target: u64,
    /// `shown` when the current catch-up started.
    from: u64,
    /// When the current catch-up started; `None` once it has caught up.
    started: Option<Instant>,
}

impl TokenDisplay {
    pub fn shown(&self) -> u64 {
        self.shown
    }

    pub fn animating(&self) -> bool {
        self.started.is_some()
    }

    /// Adopts a new confirmed total, continuing from what is already drawn.
    /// The in-flight catch-up advances to `now` first, so a counter that was
    /// hidden or overwritten while time passed never restarts from a stale
    /// value when a later report retargets it. Repeating the current target
    /// keeps that catch-up alive instead of restarting it, so a usage report
    /// without new output costs nothing.
    pub fn retarget(&mut self, target: u64, now: Instant) {
        self.tick(now);
        if target == self.target {
            return;
        }
        self.target = target;
        if target <= self.shown {
            // Only a lifecycle reset lowers the total; show it at once rather
            // than animating backwards or through a stale path.
            self.shown = target;
            self.started = None;
            return;
        }
        // One extra token has no intermediate integer to show. Delaying it
        // until the end of an animation would read as a late jump.
        if target - self.shown <= 1 {
            self.shown = target;
            self.started = None;
            return;
        }
        self.from = self.shown;
        self.started = Some(now);
    }

    /// Advances the drawn value toward the confirmed target.
    pub fn tick(&mut self, now: Instant) {
        let Some(started) = self.started else {
            return;
        };
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= CATCH_UP {
            self.shown = self.target;
            self.started = None;
            return;
        }
        let progress = elapsed.as_secs_f64() / CATCH_UP.as_secs_f64();
        // Ease-out cubic, like a page glide: quick to respond, gentle to land.
        let eased = 1.0 - (1.0 - progress).powi(3);
        let span = self.target - self.from;
        let next = self.from + (span as f64 * eased) as u64;
        self.shown = next.clamp(self.shown, self.target);
    }

    /// Shows a confirmed total immediately, cancelling any catch-up. Used on
    /// settlement or after replaying historical usage.
    pub fn snap(&mut self, target: u64) {
        self.shown = target;
        self.target = target;
        self.from = target;
        self.started = None;
    }

    /// Forgets all presentation state. Never carries an animation between
    /// sessions or across a disconnected Harness; cumulative usage itself
    /// spans turns, so a turn boundary must not reset it.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn compact_tokens_preserve_boundaries() {
        for (count, expected) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1.0k"),
            (1_234, "1.2k"),
            (12_345, "12.3k"),
            (999_999, "1000.0k"),
            (1_000_000, "1.0M"),
            (1_234_567, "1.2M"),
            (9_900_000, "9.9M"),
            (12_345_678, "12.3M"),
        ] {
            assert_eq!(compact(count), expected, "{count}");
        }
    }

    #[test]
    fn context_tokens_keep_two_million_decimals_and_boundaries() {
        for (count, expected) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1.0k"),
            (1_234, "1.2k"),
            (12_345, "12.3k"),
            (999_999, "1000.0k"),
            (1_000_000, "1.00M"),
            (1_234_567, "1.23M"),
            (1_500_000, "1.50M"),
            (9_900_000, "9.90M"),
            (12_345_678, "12.35M"),
        ] {
            assert_eq!(context(count), expected, "{count}");
        }
    }

    #[test]
    fn millions_format_any_count_for_the_footer() {
        for (count, expected) in [
            (0, "0.0M"),
            (999, "0.0M"),
            (1_000, "0.0M"),
            (999_999, "1.0M"),
            (1_000_000, "1.0M"),
            (1_234_567, "1.2M"),
            (12_300_000, "12.3M"),
        ] {
            assert_eq!(millions(count), expected, "{count}");
        }
    }

    #[test]
    fn first_update_progresses_monotonically_and_converges_exactly() {
        let start = Instant::now();
        let mut display = TokenDisplay::default();
        display.retarget(380, start);
        assert!(display.animating());
        assert_eq!(display.shown(), 0);

        let mut previous = 0;
        for ms in (1..CATCH_UP.as_millis() as u64).step_by(16) {
            display.tick(at(start, ms));
            assert!(
                display.shown() >= previous,
                "went backwards at {ms} ms: {} -> {}",
                previous,
                display.shown()
            );
            assert!(display.shown() <= 380, "overshot at {ms} ms");
            previous = display.shown();
        }
        assert!(previous > 0 && previous < 380, "last frame: {previous}");

        display.tick(start + CATCH_UP);
        assert_eq!(display.shown(), 380);
        assert!(!display.animating());
    }

    #[test]
    fn retargeting_continues_from_the_displayed_value() {
        let start = Instant::now();
        let mut display = TokenDisplay::default();
        display.retarget(380, start);
        display.tick(at(start, 100));
        let shown = display.shown();
        assert!(shown > 0 && shown < 380, "{shown}");

        display.retarget(500, at(start, 100));
        assert_eq!(display.shown(), shown, "retarget must not move the display");
        assert!(display.animating());

        let mut previous = shown;
        for ms in (101..100 + CATCH_UP.as_millis() as u64).step_by(16) {
            display.tick(at(start, ms));
            assert!(display.shown() >= previous);
            assert!(display.shown() <= 500);
            previous = display.shown();
        }
        display.tick(at(start, 100) + CATCH_UP);
        assert_eq!(display.shown(), 500);
        assert!(!display.animating());
    }

    #[test]
    fn repeating_the_target_does_not_restart_the_catch_up() {
        let start = Instant::now();
        let mut display = TokenDisplay::default();
        display.retarget(500, start);
        display.tick(at(start, 120));
        let shown = display.shown();

        // A report with no new output must not extend the original deadline.
        // It still advances the drawn value to the report's timestamp.
        display.retarget(500, at(start, 160));
        let advanced = display.shown();
        assert!(advanced > shown && advanced < 500, "{shown} -> {advanced}");
        display.tick(start + CATCH_UP);
        assert_eq!(display.shown(), 500);
        assert!(!display.animating());
    }

    #[test]
    fn large_and_small_updates_converge_without_overshoot() {
        let start = Instant::now();
        let mut display = TokenDisplay::default();

        // A large jump still uses the same short, bounded catch-up.
        display.retarget(4_000_000, start);
        let mut previous = 0;
        for ms in (1..CATCH_UP.as_millis() as u64).step_by(8) {
            display.tick(at(start, ms));
            assert!(display.shown() >= previous);
            assert!(display.shown() < 4_000_000);
            previous = display.shown();
        }
        display.tick(start + CATCH_UP);
        assert_eq!(display.shown(), 4_000_000);
        assert!(!display.animating());

        // One token has no intermediate integer; it appears at once instead of
        // waiting for an animation that could never draw a step.
        display.retarget(4_000_001, start);
        assert_eq!(display.shown(), 4_000_001);
        assert!(!display.animating());

        // A two-token increase animates through one visible intermediate.
        display.retarget(4_000_003, start);
        assert!(display.animating());
        display.tick(start + CATCH_UP / 2);
        assert_eq!(display.shown(), 4_000_002);
        display.tick(start + CATCH_UP);
        assert_eq!(display.shown(), 4_000_003);
    }

    #[test]
    fn snap_and_reset_cancel_an_in_flight_catch_up() {
        let start = Instant::now();
        let mut display = TokenDisplay::default();
        display.retarget(900, start);
        display.tick(at(start, 80));
        assert!(display.animating());

        display.snap(640);
        assert_eq!(display.shown(), 640);
        assert!(!display.animating());
        display.tick(start + CATCH_UP);
        assert_eq!(display.shown(), 640);

        display.retarget(1_200, start);
        assert!(display.animating());
        display.reset();
        assert_eq!(display.shown(), 0);
        assert!(!display.animating());
        display.tick(start + CATCH_UP);
        assert_eq!(display.shown(), 0);
    }

    #[test]
    fn a_lowered_target_snaps_rather_than_animating_backwards() {
        let start = Instant::now();
        let mut display = TokenDisplay::default();
        display.retarget(800, start);
        display.tick(at(start, 80));
        display.retarget(100, at(start, 90));
        assert_eq!(display.shown(), 100);
        assert!(!display.animating());
    }
}
