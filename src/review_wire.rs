//! Decode bounded, read-only Harness results without moving the live event cursor.
use crate::transport::{
    ChangeCounts, ChangedFile, HistoryPage, SearchHit, SearchPage, SessionEntry, TurnChanges,
    TurnDiff, TurnEntry, TurnPage,
};
use serde_json::Value;

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn counts(value: &Value) -> Option<ChangeCounts> {
    Some(ChangeCounts {
        total: value["total"].as_u64()?,
        added: value["added"].as_u64()?,
        deleted: value["deleted"].as_u64()?,
    })
}

pub fn turns(result: &Value) -> TurnPage {
    TurnPage {
        has_more: result["hasMore"] == true,
        turns: array(&result["turns"])
            .filter_map(|row| {
                Some(TurnEntry {
                    turn: row["turn"].as_u64()?,
                    seq: row["seq"].as_u64()?,
                    prompt: text(&row["prompt"]),
                    response: text(&row["response"]),
                    changes_seq: row["changesSeq"].as_u64(),
                    changes: counts(&row["changes"]),
                })
            })
            .collect(),
    }
}

pub fn changes(result: &Value) -> Option<TurnChanges> {
    let summary = &result["summary"];
    Some(TurnChanges {
        counts: counts(summary)?,
        files: array(&summary["files"])
            .map(|file| ChangedFile {
                // Keep indices aligned with Harness's file ordering.
                display: text(&file["display"])
                    .or_else(|| text(&file["path"]))
                    .unwrap_or_else(|| "Unknown file".into()),
                added: file["added"].as_u64(),
                deleted: file["deleted"].as_u64(),
            })
            .collect(),
    })
}

pub fn diff(result: &Value) -> Option<TurnDiff> {
    let diff = &result["diff"];
    let mut lines = Vec::new();
    match diff["kind"].as_str()? {
        "binary" => lines.push("Binary file · no text diff".into()),
        "oversized" => lines.push("Harness did not retain a text comparison for this file".into()),
        "text" => {
            if diff["coarse"] == true {
                lines.push("Harness calculated a coarse comparison".into());
            }
            for hunk in array(&diff["hunks"]) {
                let number = |name: &str| hunk[name].as_u64().unwrap_or(0);
                lines.push(format!(
                    "@@ -{},{} +{},{} @@",
                    number("oldStart"),
                    number("oldLines"),
                    number("newStart"),
                    number("newLines")
                ));
                lines.extend(array(&hunk["lines"]).filter_map(text));
            }
            if lines.is_empty() {
                lines.push("No text hunks recorded".into());
            }
        }
        _ => return None,
    }
    Some(TurnDiff { lines })
}

pub fn search(result: &Value) -> SearchPage {
    SearchPage {
        next_cursor: text(&result["nextCursor"]),
        hits: array(&result["hits"])
            .filter_map(|hit| {
                Some(SearchHit {
                    session: SessionEntry {
                        id: text(&hit["id"])?,
                        title: text(&hit["title"]),
                        // Search hit rows show snippets, not an age, and the
                        // bridge sends no `openedAt` for them; creation time
                        // only fills SessionEntry's shared timestamp field.
                        opened_ms: hit["createdAt"].as_u64().unwrap_or(0),
                        cwd: text(&hit["cwd"]),
                        live: hit["live"] == true,
                        delegated: false,
                        title_unavailable: false,
                        title_loaded: true,
                        resume_id: None,
                    },
                    seq: hit["seq"].as_u64()?,
                    snippet: text(&hit["snippet"]).unwrap_or_default(),
                })
            })
            .collect(),
    }
}

pub fn older(result: &Value) -> Result<HistoryPage, String> {
    let log_end = result["logEnd"]
        .as_u64()
        .ok_or_else(|| "Missing log end in the saved transcript page".to_owned())?;
    let mut rows = Vec::new();
    let mut seqs = Vec::new();
    for event in array(&result["events"]) {
        let data = &event["data"];
        let rendered = match event["type"].as_str() {
            Some("user/message") if data["source"]["kind"] == "user" => {
                let body = crate::sdk::content_text(&data["content"]);
                (!body.is_empty()).then(|| format!("› {body}"))
            }
            Some("assistant/message") => {
                let answer = crate::sdk::content_text(&data["message"]["content"]);
                (!answer.is_empty()).then(|| format!("● {answer}"))
            }
            Some("tool/call") => data["name"].as_str().map(|tool| format!("◇ {tool}")),
            Some("command/run") => data["name"].as_str().map(|name| {
                let args = data["args"].as_str().unwrap_or_default();
                format!("› /{name}{args}")
            }),
            Some("command/done") => data["text"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(|text| format!("● {text}")),
            _ => None,
        };
        if let Some(row) = rendered {
            rows.push(row);
            seqs.push(event["seq"].as_u64().unwrap_or(u64::MAX));
        }
    }
    Ok(HistoryPage {
        cursor: result["cursor"].as_u64(),
        has_more: result["hasMore"] == true,
        log_end,
        rows,
        seqs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn history_pager_shows_durable_human_input_not_inbox_or_injected_context() {
        let page = older(&json!({"cursor": 3, "hasMore": true, "logEnd": 12, "events": [
            {"seq": 0, "type": "agent/inbox/spliced", "data": {"inserted": [{"content": "queued"}]}},
            {"seq": 1, "type": "user/message", "data": {"source": {"kind": "system"}, "content": "hidden"}},
            {"seq": 2, "type": "user/message", "data": {"source": {"kind": "user"}, "content": [
                {"type":"text", "text":"prompt"}, {"type":"file", "attachment":{"name":"report"}}
            ]}},
            {"seq": 3, "type": "assistant/message", "data": {"message":{"content":[{"type":"text","text":"reply"}]}}}
        ]})).unwrap();
        assert_eq!(page.cursor, Some(3));
        assert!(page.has_more);
        assert_eq!(page.log_end, 12);
        assert_eq!(page.rows, ["› prompt\n▤ report", "● reply"]);
        // Row seqs track the raw log positions behind the filtered rows.
        assert_eq!(page.seqs, [2, 3]);
    }

    #[test]
    fn diff_preserves_harness_hunk_prefixes_and_nontext_states() {
        let diff = diff(&json!({"diff":{"kind":"text","hunks":[
            {"oldStart":2,"oldLines":2,"newStart":3,"newLines":2,
             "lines":[" unchanged","-old","+new"]}
        ]}}))
        .unwrap();
        assert_eq!(
            diff.lines,
            ["@@ -2,2 +3,2 @@", " unchanged", "-old", "+new"]
        );
        assert!(super::diff(&json!({"diff":null})).is_none());
        assert_eq!(
            super::diff(&json!({"diff":{"kind":"binary"}}))
                .unwrap()
                .lines,
            ["Binary file · no text diff"]
        );
    }
}
