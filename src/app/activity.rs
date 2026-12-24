//! What the status row says Harness is doing, and for how long.

use super::{App, Connection, LiveKind};
use std::time::{Duration, Instant};

/// What the status row says Harness is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Sending,
    Writing,
    Thinking,
    /// Tool-call arguments are streaming; the transcript names the call and
    /// the status row shows the generic `Working` verb.
    Preparing,
    Working,
}

impl Verb {
    /// The status-row label. Preparing has no separate label here: the
    /// transcript names the call, so the status row only says `Working`.
    pub fn label(self) -> &'static str {
        match self {
            Verb::Sending => "Sending",
            Verb::Writing => "Writing",
            Verb::Thinking => "Thinking",
            Verb::Preparing | Verb::Working => "Working",
        }
    }

    /// For the turn-finished row: `Thought for 2m 57s`. Preparing a call
    /// is the model writing its arguments, so it counts as writing.
    pub fn past(self) -> &'static str {
        match self {
            Verb::Thinking => "Thought",
            Verb::Writing | Verb::Preparing => "Wrote",
            Verb::Sending | Verb::Working => "Worked",
        }
    }
}

/// A finished turn, for the row above the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    /// The working verb shown longest.
    pub verb: Verb,
    pub elapsed: Duration,
    /// Local wall-clock time it finished, e.g. `3:29 PM`.
    pub at: String,
}

/// The local time of day as `3:29 PM`.
fn local_clock() -> String {
    // SAFETY: `time` and `localtime_r` only write the out-parameters.
    let (hour, minute) = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return String::new();
        }
        (tm.tm_hour, tm.tm_min)
    };
    let suffix = if hour < 12 { "AM" } else { "PM" };
    let hour = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    format!("{hour}:{minute:02} {suffix}")
}

impl App {
    fn waiting_for_user_or_compaction(&self) -> bool {
        self.awaiting_response().is_some() || self.approval_active() || self.compacting.is_some()
    }

    /// The verb the status row shows while Harness works, if it works.
    /// Waiting for the user, compaction and other static statuses show no
    /// working verb and do not count as work.
    pub(crate) fn working_verb(&self) -> Option<Verb> {
        if self.connection != Connection::Ready || !self.busy() {
            return None;
        }
        if self.waiting_for_user_or_compaction() {
            return None;
        }
        // The latest kind of output wins: reasoning followed by a tool
        // call's arguments reads as preparing that call, not thinking.
        Some(match self.live.as_ref().and_then(|live| live.latest) {
            _ if self.admitting && !self.running => Verb::Sending,
            Some(LiveKind::Text) => Verb::Writing,
            Some(LiveKind::Reasoning) => Verb::Thinking,
            Some(LiveKind::Tool) => Verb::Preparing,
            None => Verb::Working,
        })
    }

    fn add_verb_time(&mut self, shown: Verb, spent: Duration) {
        // Verbs with the same past tense (writing a reply, preparing a
        // call's arguments) share one total.
        match self
            .turn_verbs
            .iter_mut()
            .find(|(other, _)| other.past() == shown.past())
        {
            Some((_, total)) => *total += spent,
            None => self.turn_verbs.push((shown, spent)),
        }
    }

    fn close_verb_interval(&mut self, now: Instant) {
        if let Some((shown, since)) = self.verb_since.take() {
            let spent = now.saturating_duration_since(since);
            self.add_verb_time(shown, spent);
        }
    }

    /// Accounts the time each working verb was shown. Waiting for the user
    /// or a compaction pauses the clock, as does history replay; only the
    /// turn actually ending (Harness no longer running, no pending decision)
    /// finalizes the turn-finished row: `✻ Thought for 2m 57s · done 3:29 PM`.
    pub(super) fn track_verb(&mut self, now: Instant) {
        if self.replaying {
            // Replay time is historical, never work: close the live interval
            // at replay start and resume after HistoryEnd.
            self.close_verb_interval(now);
            return;
        }
        if !self.running {
            // Sending a prompt or an idle update is not work. Close the
            // active interval and finalize only when a turn has ended and no
            // decision or compaction is still waiting.
            self.close_verb_interval(now);
            if self.waiting_for_user_or_compaction() || self.turn_verbs.is_empty() {
                return;
            }
            let turn = std::mem::take(&mut self.turn_verbs);
            let elapsed: Duration = turn.iter().map(|(_, spent)| *spent).sum();
            // Any completed turn replaces the previous turn's row, even when
            // the new turn was too short to show one.
            self.finished = None;
            if let Some((verb, _)) = turn.iter().max_by_key(|(_, spent)| *spent)
                && elapsed >= Duration::from_secs(1)
            {
                self.finished = Some(Finished {
                    verb: *verb,
                    elapsed,
                    at: local_clock(),
                });
            }
            return;
        }
        let verb = self.working_verb().filter(|verb| *verb != Verb::Sending);
        if self.verb_since.map(|(shown, _)| shown) == verb {
            return;
        }
        self.close_verb_interval(now);
        // A pause (waiting for the user, compaction) keeps the accumulated
        // time and resumes when work is shown again.
        if let Some(verb) = verb {
            self.finished = None;
            self.verb_since = Some((verb, now));
        }
    }

    /// Records whether a turn is running and resyncs the activity clock
    /// through `sync_activity_clock` (which owns `started`); this never
    /// writes `started` itself. Stopping a turn on a Ready, idle,
    /// non-compacting session therefore stops the clock and settles the token
    /// display.
    pub(super) fn set_running(&mut self, running: bool) {
        self.running = running;
        if running {
            // A new turn replaces any finished row from the previous one.
            self.finished = None;
        }
        if !running {
            self.stopping = false;
            // An idle session has no live turn. A running status on its own
            // does not make the previous turn live again: only `TurnStarted`
            // does that.
            self.transcript.set_live(false);
            // Harness abandons approvals when the turn stops; drop stale ones.
            self.interactions
                .retain(|interaction| !interaction.is_approval());
        }
        self.sync_activity_clock();
    }

    /// The only writer of `started` during update handling. The clock runs
    /// while Harness is connecting or reopening a session, and while a
    /// submission, turn, compaction or shell command is live on an attached session; a turn
    /// keeps its own clock across an automatic compaction inside it.
    pub(super) fn sync_activity_clock(&mut self) {
        let active = match self.connection {
            Connection::Connecting | Connection::Resuming => true,
            Connection::Ready => self.busy() || self.compacting.is_some() || self.shell_running(),
            Connection::Unattached | Connection::Lost => false,
        };
        if active {
            self.started.get_or_insert_with(Instant::now);
        } else {
            self.started = None;
            // Settle on the confirmed cumulative total instead of carrying a
            // catch-up into the next idle state.
            self.token_display.snap(self.usage.1);
        }
    }

    /// Starts the activity clock afresh for a new phase, if one is active.
    pub(super) fn restart_activity_clock(&mut self) {
        self.started = None;
        self.sync_activity_clock();
    }
}
