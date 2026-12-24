//! How long something has been going on, not counting pauses.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stopwatch {
    spent: Duration,
    since: Option<Instant>,
}

impl Stopwatch {
    pub fn started(now: Instant) -> Self {
        Self {
            spent: Duration::ZERO,
            since: Some(now),
        }
    }

    pub fn run(&mut self, now: Instant) {
        self.since.get_or_insert(now);
    }

    pub fn pause(&mut self, now: Instant) {
        self.spent = self.elapsed(now);
        self.since = None;
    }

    pub fn elapsed(&self, now: Instant) -> Duration {
        self.spent
            + self
                .since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }

    /// When the whole seconds shown change next, unless it is paused.
    pub fn next_second(&self, now: Instant) -> Option<Instant> {
        self.since?;
        let past = self.elapsed(now).subsec_nanos();
        now.checked_add(Duration::from_secs(1) - Duration::from_nanos(past.into()))
    }
}

pub(crate) fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3_599 if seconds.is_multiple_of(60) => format!("{}m", seconds / 60),
        60..=3_599 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ if seconds.is_multiple_of(3_600) => format!("{}h", seconds / 3_600),
        _ => format!("{}h {:02}m", seconds / 3_600, (seconds % 3_600) / 60),
    }
}

/// Milliseconds until [`format_duration`] shows something else.
pub fn next_change(ms: u64) -> u64 {
    let step = if ms < 3_600_000 { 1_000 } else { 60_000 };
    step - ms % step
}

/// `48s`, once there is a whole second to show.
pub fn whole_seconds(elapsed: Duration) -> Option<String> {
    (elapsed >= Duration::from_secs(1)).then(|| format_duration(elapsed.as_millis() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_format_matches_activity_boundaries() {
        let cases = [
            (0, "0s"),
            (59, "59s"),
            (60, "1m"),
            (61, "1m 01s"),
            (3599, "59m 59s"),
            (3600, "1h"),
            (3665, "1h 01m"),
            (90_061, "25h 01m"),
        ];
        for (seconds, expected) in cases {
            assert_eq!(format_duration(seconds * 1000), expected);
        }
    }

    #[test]
    fn pauses_do_not_count_and_the_next_second_is_exact() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut watch = Stopwatch::default();
        assert_eq!(watch.next_second(t0), None);
        watch.run(t0);
        watch.run(at(300));
        assert_eq!(watch.next_second(at(400)), Some(at(1000)));
        watch.pause(at(1500));
        assert_eq!(watch.elapsed(at(9000)), Duration::from_millis(1500));
        assert_eq!(watch.next_second(at(9000)), None);
        watch.run(at(9000));
        assert_eq!(watch.next_second(at(9000)), Some(at(9500)));
        assert_eq!(whole_seconds(Duration::from_millis(999)), None);
        assert_eq!(
            whole_seconds(watch.elapsed(at(9500))).as_deref(),
            Some("2s")
        );
    }
}
