//! Shell commands the user runs with `!`: what Harness reports about them.

use crate::display::safe_text_owned;
use serde_json::Value;

/// How a command ended.
#[derive(Clone, Debug, PartialEq)]
pub enum End {
    Exited(i64),
    Killed(String),
    /// The user stopped it.
    Stopped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    /// Standard output and error, in the order written.
    pub output: String,
    pub end: End,
    /// `output` is only the end of what it wrote; Harness may name a file
    /// with all of it.
    pub cut: Option<String>,
    /// How long it ran, in milliseconds.
    pub took: Option<u64>,
    /// Harness could not add it to the conversation.
    pub unrecorded: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Running, with the newest output so far.
    Running(String),
    Done(Finished),
    /// It never ran, or its outcome is unknown.
    Failed(String),
}

impl State {
    pub fn running(&self) -> bool {
        matches!(self, Self::Running(_))
    }

    /// The bridge's account of a finished command.
    pub fn finished(result: &Value, output: &str) -> Self {
        let end = if result["stopped"] == true {
            End::Stopped
        } else if let Some(signal) = result["signal"].as_str() {
            End::Killed(plain(signal))
        } else if let Some(code) = result["exitCode"].as_i64() {
            End::Exited(code)
        } else {
            return Self::Failed("Harness did not say how the command ended".into());
        };
        Self::Done(Finished {
            output: plain(output),
            end,
            cut: (result["truncated"] == true)
                .then(|| plain(result["spillPath"].as_str().unwrap_or_default())),
            took: result["durationMs"].as_u64(),
            unrecorded: result["unrecorded"] == true,
        })
    }
}

/// A finished command as Harness recorded it for the model: its run, command
/// and outcome. `None` for any other message.
pub fn recorded(message: &Value) -> Option<(u64, String, State)> {
    let source = &message["source"];
    if source["kind"] != "user-shell" {
        return None;
    }
    // The bridge writes the output as the second of three blocks.
    let output = message["content"][1]["text"].as_str()?;
    Some((
        source["run"].as_u64()?,
        source["command"].as_str()?.to_owned(),
        State::finished(source, output),
    ))
}

/// Terminal output as text: escape sequences are dropped, a carriage return
/// starts its line again, and other control characters are made safe to draw.
pub fn plain(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            // One that never ends stops at the end of its line, so it cannot
            // hide what follows.
            '\u{1b}' => match chars.next_if(|ch| !ch.is_control()) {
                Some('[') => {
                    while chars
                        .next_if(|ch| !ch.is_control())
                        .is_some_and(|ch| !('@'..='~').contains(&ch))
                    {}
                }
                // A title or link, or a device, privacy or application string.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(ch) = chars.next_if(|ch| *ch != '\n') {
                        if ch == '\u{7}' || (ch == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                // A character set takes one more character.
                Some('(' | ')') => drop(chars.next_if(|ch| !ch.is_control())),
                _ => {}
            },
            '\r' if chars.peek().is_none_or(|next| matches!(next, '\n' | '\r')) => {}
            '\r' => shown.truncate(shown.rfind('\n').map_or(0, |at| at + 1)),
            '\u{8}' if !shown.ends_with('\n') => drop(shown.pop()),
            '\t' => shown.push_str("    "),
            ch => shown.push(ch),
        }
    }
    safe_text_owned(shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn terminal_output_becomes_plain_text() {
        for (raw, shown) in [
            ("\u{1b}[1;31mred\u{1b}[0m\n", "red\n"),
            (
                "\u{1b}]8;;https://x.test\u{1b}\\link\u{1b}]8;;\u{7} end",
                "link end",
            ),
            ("one\r\ntwo\r\n", "one\ntwo\n"),
            ("top\n 10%\r 50%\r100%\ndone", "top\n100%\ndone"),
            ("a\tb", "a    b"),
            ("ab\u{8}c", "ac"),
            ("\u{1b}(Bx\u{1b}", "x"),
            ("bell\u{7}", "bell\u{fffd}"),
            // A sequence that never ends does not hide the lines after it.
            ("a\u{1b}]0;title\nb", "a\nb"),
            ("a\u{1b}[12\nb", "a\nb"),
            ("a\u{1b}\nb", "a\nb"),
            ("a\u{1b}Pq#0\u{1b}\\b\u{1b}_x\u{1b}\\c", "abc"),
        ] {
            assert_eq!(plain(raw), shown, "{raw:?}");
        }
    }

    #[test]
    fn a_recorded_command_reads_back() {
        let mut message = json!({
            "source": {"kind": "user-shell", "run": 7, "command": "make", "exitCode": 2,
                "signal": null, "stopped": false, "truncated": true, "spillPath": "/tmp/all",
                "durationMs": 2100},
            "content": [{"text": "…"}, {"text": "failed\n"}, {"text": "…"}],
        });
        let (run, command, state) = recorded(&message).unwrap();
        assert_eq!((run, command.as_str()), (7, "make"));
        assert_eq!(
            state,
            State::Done(Finished {
                output: "failed\n".into(),
                end: End::Exited(2),
                cut: Some("/tmp/all".into()),
                took: Some(2100),
                unrecorded: false,
            })
        );
        message["source"]["kind"] = json!("user");
        assert_eq!(recorded(&message), None);
    }
}
