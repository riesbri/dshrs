//! The permission picker and the lifecycle of one permission preset change.

use super::{App, Connection, Effect, InfoFor, Tone};
use crate::{
    display::safe_text,
    modal::{Modal, PickerKind},
    picker::{Item, Picker},
    transport::{Control, PermissionList, PermissionPreset, PermissionSelection},
};

/// One outstanding permission control. Only the newest read or mutation may
/// touch the composer's permission controls or the footer's verified state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PermissionChange {
    /// A live catalog read; the request id owns any eventual reply.
    Reading(u64),
    /// The bridge is applying a preset. Additional changes are ignored.
    Applying,
    /// The mutation settled; only the authoritative effective-status read may
    /// finish this change.
    Confirming,
}

impl App {
    pub(super) fn open_permissions(&mut self, direct: Option<String>) -> Option<Effect> {
        if !self.permission_change_ready() {
            return None;
        }
        let origin = self.draft.text().to_owned();
        self.permission_request += 1;
        let request_id = self.permission_request;
        self.permission_origin = Some(origin);
        self.permission_change = Some(PermissionChange::Reading(request_id));
        if let Some(target) = direct {
            self.cancel_selection();
            self.modal = Some(Modal::PermissionRead { request_id, target });
        } else {
            self.open_picker(
                PickerKind::Permissions {
                    request_id,
                    revision: String::new(),
                    current: String::new(),
                    options: Vec::new(),
                },
                Picker::new(
                    "Permission presets",
                    "Enter apply · Esc close",
                    "Reading permission presets from Harness…",
                )
                .docked(),
            );
        }
        Some(Effect::Control(Control::Permissions { request_id }))
    }

    /// Remember the current preset only from an authoritative catalog read.
    fn note_permission_list(&mut self, list: &PermissionList) {
        if !self.permission_refresh && !self.info_for.values().any(|p| *p == InfoFor::Permission) {
            self.permission = safe_text(&list.current);
        }
    }

    pub(super) fn permissions_loaded(
        &mut self,
        request_id: u64,
        result: Result<PermissionList, String>,
    ) {
        if self.permission_change != Some(PermissionChange::Reading(request_id)) {
            return;
        }
        self.permission_change = None;
        let direct = match &self.modal {
            Some(Modal::PermissionRead {
                request_id: pending,
                target,
            }) if *pending == request_id => Some(target.clone()),
            _ => None,
        };
        if let Some(target) = direct {
            self.modal = None;
            let list = match result {
                Ok(list) => list,
                Err(error) => {
                    self.permission_origin = None;
                    self.notify(
                        format!(
                            "Could not read permission presets: {} · draft kept",
                            safe_text(&error)
                        ),
                        Tone::Warning,
                    );
                    return;
                }
            };
            self.note_permission_list(&list);
            let Some(preset) = list
                .options
                .into_iter()
                .find(|option| option.value == target)
            else {
                self.permission_origin = None;
                self.notify(
                    format!(
                        "Unknown permission preset: {} · draft kept",
                        safe_text(&target)
                    ),
                    Tone::Warning,
                );
                return;
            };
            if preset.value == list.current {
                self.consume_permission_draft();
                self.notify(
                    format!("Permissions: {}", safe_text(&list.current)),
                    Tone::Info,
                );
                return;
            }
            if let Some(effect) = self.submit_permission(preset, list.revision) {
                self.effects.push(effect);
            }
            return;
        }
        if let Some(Modal::Picker {
            picker,
            kind:
                PickerKind::Permissions {
                    request_id: pending,
                    revision,
                    current,
                    options,
                },
        }) = &mut self.modal
        {
            if *pending != request_id {
                return;
            }
            let list = match result {
                Ok(list) => list,
                Err(error) => {
                    picker.empty =
                        format!("Could not read permission presets: {}", safe_text(&error));
                    return;
                }
            };
            if !list
                .options
                .iter()
                .any(|option| option.value == list.current)
            {
                picker.title =
                    format!("Permission presets · current: {}", safe_text(&list.current));
            }
            picker.empty = "No permission presets available".into();
            picker.set_page_items(
                list.options
                    .iter()
                    .map(|preset| {
                        let mut detail =
                            safe_text(preset.description.as_deref().unwrap_or_default())
                                .replace('\n', " ");
                        if !matches!(preset.sandbox.as_str(), "read-only" | "workspace-write") {
                            detail = if detail.is_empty() {
                                "unrestricted".into()
                            } else {
                                format!("unrestricted · {detail}")
                            };
                        }
                        Item {
                            search: String::new(),
                            label: safe_text(&preset.name).replace('\n', " "),
                            badge: (preset.value == list.current)
                                .then(|| ("current".into(), Tone::Info)),
                            detail,
                            value: preset.value.clone(),
                        }
                    })
                    .collect(),
            );
            picker.select_value(&list.current);
            if !self.permission_refresh
                && !self.info_for.values().any(|p| *p == InfoFor::Permission)
            {
                self.permission = safe_text(&list.current);
            }
            *revision = list.revision;
            *current = list.current;
            *options = list.options;
            return;
        }
        // Alt+P cycles the live catalog in its configured order.
        let list = match result {
            Ok(list) => list,
            Err(error) => {
                self.notify(
                    format!("Could not read permission presets: {}", safe_text(&error)),
                    Tone::Warning,
                );
                return;
            }
        };
        self.note_permission_list(&list);
        if list.options.is_empty() {
            self.notify("No permission presets available", Tone::Warning);
            return;
        }
        let Some(index) = list
            .options
            .iter()
            .position(|option| option.value == list.current)
        else {
            self.notify(
                "Current permissions are not in Harness's preset catalog · use /permissions",
                Tone::Warning,
            );
            return;
        };
        let next = list.options[(index + 1) % list.options.len()].clone();
        if next.value == list.current {
            self.notify(
                format!(
                    "Only one permission preset is available: {}",
                    safe_text(&next.value)
                ),
                Tone::Info,
            );
            return;
        }
        if let Some(effect) = self.submit_permission(next, list.revision) {
            self.effects.push(effect);
        }
    }

    /// Alt+G: submit Harness's own `/plan` or `/plan off` without touching the
    /// composer. The shortcut uses the ordinary admission lifecycle but its
    /// acceptance must not consume a draft that happens to equal the command,
    /// clear history browsing or add a history entry.
    pub(super) fn toggle_plan_mode(&mut self) -> Option<Effect> {
        if self.admitting && self.shortcut_submission {
            self.notify("Changing plan mode…", Tone::Info);
            return None;
        }
        if !self.submission_ready() {
            return None;
        }
        if !self.staged.is_empty() {
            self.notify(
                "Remove staged attachments before toggling plan mode · draft kept",
                Tone::Warning,
            );
            return None;
        }
        // Harness appends plan/mode before command/done and the session/query
        // response, so this authoritative flag is already fresh when the prior
        // admission closes; no separate pending-mode state is needed.
        let (text, entering) = if self.plan_mode {
            ("/plan off", false)
        } else {
            ("/plan", true)
        };
        self.begin_shortcut_submission(text.to_owned());
        self.notify(
            if entering {
                "Entering plan mode…"
            } else {
                "Leaving plan mode…"
            },
            Tone::Info,
        );
        Some(Effect::Submit(text.to_owned()))
    }

    /// Alt+P: read the live catalog, then apply its next preset directly.
    pub(super) fn cycle_permission(&mut self) -> Option<Effect> {
        if !self.permission_change_ready() {
            return None;
        }
        self.permission_origin = None;
        self.permission_request += 1;
        let request_id = self.permission_request;
        self.permission_change = Some(PermissionChange::Reading(request_id));
        Some(Effect::Control(Control::Permissions { request_id }))
    }

    pub(super) fn choose_permission(
        &mut self,
        preset: PermissionPreset,
        revision: String,
        current: String,
    ) -> Option<Effect> {
        if preset.value == current {
            self.consume_permission_draft();
            self.notify(format!("Permissions: {}", safe_text(&current)), Tone::Info);
            return None;
        }
        self.submit_permission(preset, revision)
    }

    fn permission_change_ready(&mut self) -> bool {
        if let Some(change) = self.permission_change {
            let reason = match change {
                PermissionChange::Reading(_) => "Reading permission presets…",
                PermissionChange::Applying => "Changing permissions…",
                PermissionChange::Confirming => "Confirming permissions…",
            };
            self.notify(reason, Tone::Info);
            return false;
        }
        if !self.bridge {
            self.notify(
                "Permission presets need the Harness bridge · draft kept",
                Tone::Warning,
            );
            return false;
        }
        self.submission_ready()
    }

    fn submit_permission(&mut self, preset: PermissionPreset, revision: String) -> Option<Effect> {
        if !self.permission_change_ready() {
            self.permission_origin = None;
            return None;
        }
        let selection = PermissionSelection {
            revision,
            value: preset.value,
            sandbox: preset.sandbox,
            approval: preset.approval,
        };
        self.permission_change = Some(PermissionChange::Applying);
        self.permission_announce = false;
        self.invalidate_permission();
        self.notify("Changing permissions…", Tone::Info);
        Some(Effect::Control(Control::ApplyPermission(selection)))
    }

    /// Consume only the untouched slash-command draft that started this
    /// permission control. A newer edit or any staged attachment stays.
    fn consume_permission_draft(&mut self) {
        let Some(origin) = self.permission_origin.take() else {
            return;
        };
        if self.draft.text() == origin {
            self.draft.clear();
            self.leave_history();
            self.popup = 0;
        }
    }

    /// Finish exactly the mutation this frontend is waiting for. A late reply
    /// for an older or already-reconciled change is discarded.
    pub(super) fn finish_permission_change(
        &mut self,
        applied: bool,
        failure: Option<(String, Tone)>,
    ) {
        if self.permission_change != Some(PermissionChange::Applying) {
            return;
        }
        self.permission_change = Some(PermissionChange::Confirming);
        self.permission_announce = applied;
        self.permission_failure = !applied;
        if applied {
            self.consume_permission_draft();
        } else {
            self.permission_origin = None;
        }
        self.invalidate_permission();
        if let Some((message, tone)) = failure {
            self.notify(message, tone);
        }
        if !self.bridge || self.connection != Connection::Ready {
            self.permission_change = None;
            self.permission_announce = false;
            self.permission_failure = false;
        }
    }

    /// Clear the transient permission-change fields. Callers keep their own
    /// dismissal, invalidation, refresh and picker-catalog behavior.
    pub(super) fn reset_permission_change(&mut self) {
        self.permission_change = None;
        self.permission_origin = None;
        self.permission_failure = false;
        self.permission_announce = false;
    }

    /// Fail closed when unprocessed lifecycle updates remain: a queued
    /// session transition could otherwise receive a permission mutation meant
    /// for the old attachment. Only an effect that has not been sent yet is
    /// dropped; an in-flight bridge call is left to settle.
    pub fn cancel_unsent_permission_change(&mut self) {
        let pending = self.effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::Control(Control::Permissions { .. } | Control::ApplyPermission(_))
            )
        });
        if !pending {
            return;
        }
        self.effects.retain(|effect| {
            !matches!(
                effect,
                Effect::Control(Control::Permissions { .. } | Control::ApplyPermission(_))
            )
        });
        self.reset_permission_change();
        self.dismiss_permission();
        self.notify(
            "Harness was still updating · permission unchanged · retry",
            Tone::Warning,
        );
    }

    pub(super) fn dismiss_permission(&mut self) {
        if matches!(self.modal, Some(Modal::PermissionRead { .. }))
            || matches!(self.picker_kind(), Some(PickerKind::Permissions { .. }))
        {
            self.modal = None;
        }
        self.permission_origin = None;
        if matches!(self.permission_change, Some(PermissionChange::Reading(_))) {
            self.permission_change = None;
        }
    }

    pub(super) fn invalidate_permission(&mut self) {
        self.permission.clear();
        if self
            .toast
            .as_ref()
            .is_some_and(|(message, _, _)| message.starts_with("Permissions: "))
        {
            self.toast = None;
        }
        self.info_for
            .retain(|_, purpose| *purpose != InfoFor::Permission);
        self.permission_refresh = true;
    }
}
