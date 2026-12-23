//! Requests Harness makes of the frontend: approvals and questions.

use super::SdkSession;
use crate::transport::{Approval, Question, Questions, Update};
use serde_json::{Value, json};
use std::io;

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
                self.emit(Update::Approval(Approval {
                    ticket,
                    tool: text(&params["toolName"]).unwrap_or_else(|| "tool".into()),
                    call: text(&params["callId"]),
                    reason: text(&params["reason"]),
                    child_session,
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
