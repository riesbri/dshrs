//! A Harness scheduled task as `/work` shows it.

use super::{WorkKey, bool_field, id_field, nonempty, number};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleState {
    Waiting,
    /// Its latest run has not finished.
    Running,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleTarget {
    ThisSession,
    OtherSession,
    /// One session of its own, used for every run.
    OwnSession,
    /// A new session for each run.
    NewSessions,
}

impl ScheduleTarget {
    pub fn label(self) -> &'static str {
        match self {
            Self::ThisSession => "this session",
            Self::OtherSession => "another session",
            Self::OwnSession => "a session of its own",
            Self::NewSessions => "a new session each time",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleAction {
    Pause,
    Resume,
    Delete,
}

impl ScheduleAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Delete => "delete",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleItem {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub state: ScheduleState,
    /// How often it runs, in words.
    pub repeat: Option<String>,
    pub next_ms: u64,
    /// Local times, as the bridge formats them.
    pub next: Option<String>,
    pub last: Option<String>,
    pub target: ScheduleTarget,
    /// Belongs to the watched session, so it can be changed here.
    pub here: bool,
    /// Harness's revision of it, absent on a task stored before it kept one.
    pub updated_at: Option<String>,
}

impl ScheduleItem {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            id: id_field(value, "id")?,
            title: nonempty(&value["title"])?,
            prompt: nonempty(&value["prompt"]).unwrap_or_default(),
            state: match value["state"].as_str()? {
                "waiting" => ScheduleState::Waiting,
                "running" => ScheduleState::Running,
                "paused" => ScheduleState::Paused,
                _ => return None,
            },
            repeat: nonempty(&value["repeat"]),
            next_ms: number(&value["next"])?,
            next: nonempty(&value["nextText"]),
            last: nonempty(&value["lastText"]),
            target: match value["target"].as_str()? {
                "this-session" => ScheduleTarget::ThisSession,
                "other-session" => ScheduleTarget::OtherSession,
                "new_once" => ScheduleTarget::OwnSession,
                "new" => ScheduleTarget::NewSessions,
                _ => return None,
            },
            here: bool_field(&value["here"]),
            updated_at: nonempty(&value["updatedAt"]),
        })
    }

    pub fn key(&self) -> WorkKey {
        WorkKey::schedule(&self.id)
    }

    /// What `p` does to it.
    pub fn toggle(&self) -> ScheduleAction {
        if self.state == ScheduleState::Paused {
            ScheduleAction::Resume
        } else {
            ScheduleAction::Pause
        }
    }
}
