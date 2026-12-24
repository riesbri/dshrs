//! Requests Harness makes of the frontend: approvals and questions.

use super::SdkSession;
use crate::transport::{Approval, Question, Questions, Update};
use serde_json::{Value, json};
use std::{collections::VecDeque, io};

pub(super) struct Ticket {
    pub(super) id: Value,
    pub(super) kind: TicketKind,
}

pub(super) enum TicketKind {
    Approval {
        session: String,
        audit_id: Option<String>,
    },
    Question(String),
}

pub(super) struct ApprovalAudit {
    pub(super) session: String,
    pub(super) id: String,
    pub(super) details: [Option<String>; 3],
}

const APPROVAL_DETAILS: [&str; 3] = ["callId", "toolName", "reason"];

/// Pending tool-call arguments of descendant sessions, by `(session, callId)`.
///
/// A child's call never reaches the root transcript, so its approval request
/// reads the arguments here. The count and total bytes are bounded; whole
/// oldest entries are evicted and one call larger than the byte bound is not
/// stored, so a shown command or edit is never a truncated prefix.
#[derive(Default)]
pub(super) struct DescendantCalls {
    entries: VecDeque<DescendantCall>,
    bytes: usize,
}

struct DescendantCall {
    session: String,
    call_id: String,
    arguments: String,
}

/// At most this many descendant calls keep their arguments at once.
pub(super) const MAX_DESCENDANT_CALLS: usize = 64;

/// At most this many argument bytes are kept across descendant calls.
pub(super) const MAX_DESCENDANT_CALL_BYTES: usize = 1024 * 1024;

impl DescendantCalls {
    /// Tracks a descendant's `tool/call` and removes its arguments on that
    /// session's `tool/result` or `turn/end`.
    pub(super) fn event(&mut self, session: &str, event: &Value) {
        let data = &event["data"];
        match event["type"].as_str() {
            Some("tool/call") => {
                let Some(call_id) = data["callId"].as_str() else {
                    return;
                };
                self.remove(session, call_id);
                let Some(arguments) = data["arguments"].as_str() else {
                    return;
                };
                if arguments.len() > MAX_DESCENDANT_CALL_BYTES {
                    return;
                }
                while self.entries.len() >= MAX_DESCENDANT_CALLS
                    || self.bytes.saturating_add(arguments.len()) > MAX_DESCENDANT_CALL_BYTES
                {
                    let Some(evicted) = self.entries.pop_front() else {
                        break;
                    };
                    self.bytes = self.bytes.saturating_sub(evicted.arguments.len());
                }
                self.bytes += arguments.len();
                self.entries.push_back(DescendantCall {
                    session: session.to_owned(),
                    call_id: call_id.to_owned(),
                    arguments: arguments.to_owned(),
                });
            }
            Some("tool/result") => {
                if let Some(call_id) = data["message"]["toolCallId"].as_str() {
                    self.remove(session, call_id);
                }
            }
            Some("turn/end") => self.remove_session(session),
            _ => {}
        }
    }

    pub(super) fn arguments(&self, session: &str, call_id: &str) -> Option<String> {
        self.entries
            .iter()
            .find(|entry| entry.session == session && entry.call_id == call_id)
            .map(|entry| entry.arguments.clone())
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn remove(&mut self, session: &str, call_id: &str) {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.session == session && entry.call_id == call_id);
        if let Some(entry) = index.and_then(|index| self.entries.remove(index)) {
            self.bytes = self.bytes.saturating_sub(entry.arguments.len());
        }
    }

    fn remove_session(&mut self, session: &str) {
        self.entries.retain(|entry| entry.session != session);
        self.bytes = self.entries.iter().map(|entry| entry.arguments.len()).sum();
    }
}

impl SdkSession {
    pub(super) fn track_approval_event(&mut self, session: &str, event: &Value) {
        let data = &event["data"];
        let ended = event["type"] == "turn/end";
        let id = data["id"].as_str();
        if event["type"] == "approval/asked" {
            if let Some(id) = id {
                self.approval_audits.push_back(ApprovalAudit {
                    session: session.to_owned(),
                    id: id.to_owned(),
                    details: APPROVAL_DETAILS.map(|key| data[key].as_str().map(str::to_owned)),
                });
                if self.approval_audits.len() > 64 {
                    self.approval_audits.pop_front();
                }
            }
            return;
        }
        if !ended && (event["type"] != "approval/decided" || id.is_none()) {
            return;
        }
        self.approval_audits
            .retain(|audit| audit.session != session || (!ended && Some(audit.id.as_str()) != id));
        let mut retired = Vec::new();
        self.tickets.retain(|ticket, pending| {
            if let TicketKind::Approval {
                session: owner,
                audit_id,
            } = &pending.kind
                && owner == session
                && (ended || audit_id.as_deref() == id)
            {
                retired.push(*ticket);
                return false;
            }
            true
        });
        for ticket in retired {
            self.emit(Update::ApprovalSettled { ticket });
        }
    }

    /// Approval and question requests are for this session or its descendants.
    pub(super) fn request_from_harness(
        &mut self,
        method: &str,
        id: Value,
        params: &Value,
    ) -> io::Result<()> {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let session = params["sessionId"].as_str().unwrap_or_default();
        if self.needs_session || (session != self.session && !self.descendants.contains(session)) {
            // SDK forwards callbacks for all its roots. An inactive root must
            // not ask the user or receive permission from this frontend.
            match method {
                "approval/request" => {
                    return self.reply_to_harness(
                        id,
                        json!({"outcome": "cancelled"}),
                        "cancel a foreign approval",
                    );
                }
                "user-question/ask" => {
                    return self.reply_to_harness(
                        id,
                        json!({"cancelled": true}),
                        "cancel a foreign question",
                    );
                }
                _ => {}
            }
        }
        let child_session = (session != self.session).then(|| session.to_owned());
        match method {
            "approval/request" => {
                // The pinned SDK callback has no audit ID. Its preceding audit
                // event uses the same session and details; only bind when those
                // identify exactly one unmatched ask. Never guess on ambiguity.
                let details = APPROVAL_DETAILS.map(|key| params[key].as_str());
                let mut matching = self
                    .approval_audits
                    .iter()
                    .enumerate()
                    .filter(|(_, audit)| {
                        audit.session == session
                            && audit.details.each_ref().map(|value| value.as_deref()) == details
                    });
                let audit_id = match (matching.next(), matching.next()) {
                    (Some((index, _)), None) => self.approval_audits.remove(index).map(|a| a.id),
                    _ => None,
                };
                let ticket = self.ticket(
                    id,
                    TicketKind::Approval {
                        session: session.to_owned(),
                        audit_id,
                    },
                );
                let arguments = child_session.as_ref().and_then(|_| {
                    self.descendant_calls
                        .arguments(session, params["callId"].as_str()?)
                });
                self.emit(Update::Approval(Approval {
                    ticket,
                    tool: text(&params["toolName"]).unwrap_or_else(|| "tool".into()),
                    call: text(&params["callId"]),
                    reason: text(&params["reason"]),
                    child_session,
                    arguments,
                }));
            }
            "user-question/ask" => {
                let items = params["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|question| Question {
                        id: text(&question["id"]).unwrap_or_default(),
                        header: text(&question["header"]),
                        question: text(&question["question"]).unwrap_or_default(),
                        detail: text(&question["detail"]),
                        options: question["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|option| {
                                (
                                    text(&option["label"]).unwrap_or_default(),
                                    text(&option["description"]),
                                )
                            })
                            .collect(),
                        multi: question["multiSelect"].as_bool().unwrap_or(false),
                        plan_review: question["intent"]["kind"] == "plan-review",
                    })
                    .collect();
                let request = text(&params["requestId"]).unwrap_or_default();
                let ticket = self.ticket(id, TicketKind::Question(request.clone()));
                self.emit(Update::Questions(Questions {
                    ticket,
                    request,
                    items,
                }));
            }
            other => {
                let message = format!("dshrs does not handle {other}");
                if let Err(error) = self
                    .sdk
                    .respond_error(id, json!({"code": -32601, "message": message}))
                {
                    return Err(
                        self.fail_critical_reply("reject an unsupported Harness request", error)
                    );
                }
            }
        }
        Ok(())
    }

    fn fail_critical_reply(&mut self, action: &str, error: io::Error) -> io::Error {
        let reason = format!("Could not {action}: response not sent ({error})");
        self.close(io::Error::other(reason.clone()));
        io::Error::other(reason)
    }

    pub(super) fn reply_to_harness(
        &mut self,
        id: Value,
        result: Value,
        action: &str,
    ) -> io::Result<()> {
        self.sdk
            .respond(id, result)
            .map_err(|error| self.fail_critical_reply(action, error))
    }

    pub(super) fn ticket(&mut self, id: Value, kind: TicketKind) -> u64 {
        self.next_ticket += 1;
        self.tickets.insert(self.next_ticket, Ticket { id, kind });
        self.next_ticket
    }
}
