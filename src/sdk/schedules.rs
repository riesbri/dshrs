//! What the transcript says about Harness's scheduled tasks: that one was
//! created, and that a turn was started by one rather than by the user.

use super::SdkSession;
use crate::{sdk::content_text, transport::Update};
use serde_json::Value;

/// Longest part of an instruction shown when a scheduled run starts.
const INSTRUCTION_CHARS: usize = 100;

impl SdkSession {
    /// Says that a `schedule_create` call made a task, once its result is in.
    pub(super) fn announce_schedule(&mut self, kind: &str, data: &Value) {
        if kind == "tool/call" {
            if data["name"] == "schedule_create"
                && let Some(id) = data["callId"].as_str()
            {
                self.scheduling.insert(id.to_owned());
            }
            return;
        }
        let message = &data["message"];
        if message["toolCallId"]
            .as_str()
            .is_some_and(|id| self.scheduling.remove(id))
            && let Some(notice) = created(&content_text(&message["content"]))
        {
            self.emit(Update::Notice(notice));
        }
    }
}

/// `None` when the call was refused: its result then has no task.
fn created(result: &str) -> Option<String> {
    let task: Value = serde_json::from_str(result).ok()?;
    let title = task["title"].as_str()?;
    task["id"].as_str()?;
    Some(format!(
        "Scheduled: {title} · /work shows, pauses or deletes it"
    ))
}

/// One line for each task whose run this message starts. Harness's notices
/// about changed tasks start nothing and give none.
pub(super) fn runs(message: &str) -> Vec<String> {
    let field = |name: &str| {
        message
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|json| serde_json::from_str::<Value>(json).ok())
    };
    let batch = field("reminders_json: ");
    let single = field("reminder_prompt_json: ");
    batch
        .iter()
        .flat_map(|batch| batch.as_array().into_iter().flatten())
        .map(|reminder| &reminder["reminder_prompt"])
        .chain(single.iter())
        .filter_map(Value::as_str)
        .map(|prompt| {
            let line = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut shown: String = line.chars().take(INSTRUCTION_CHARS).collect();
            if shown.len() < line.len() {
                shown.push('…');
            }
            format!("Scheduled run: {shown}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_created_task_is_announced_and_a_refused_one_is_not() {
        let task = r#"{"id":"schedule-1","title":"Watch PRs"}"#;
        assert_eq!(
            created(task).unwrap(),
            "Scheduled: Watch PRs · /work shows, pauses or deletes it"
        );
        assert_eq!(created(r#"{"code":"not_future","message":"no"}"#), None);
        assert_eq!(created("not json"), None);
    }

    #[test]
    fn each_run_gets_one_line_and_a_change_notice_none() {
        let batch = "[SCHEDULE REMINDER BATCH]\nThis is a scheduled message from the user\n\
            reminders_json: [{\"schedule_id\":\"a\",\"reminder_prompt\":\"Look\\nat it\"},\
            {\"schedule_id\":\"b\",\"reminder_prompt\":\"Report\"}]";
        assert_eq!(
            runs(batch),
            ["Scheduled run: Look at it", "Scheduled run: Report"]
        );
        let long = format!("reminder_prompt_json: \"{}\"", "é".repeat(200));
        assert_eq!(
            runs(&long),
            [format!("Scheduled run: {}…", "é".repeat(INSTRUCTION_CHARS))]
        );
        assert!(runs("[SCHEDULE CHANGE]\nchange: updated").is_empty());
    }
}
