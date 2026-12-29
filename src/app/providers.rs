//! Providers, sign-in, models and the custom-provider and settings editors.

use super::{App, Effect, MODEL_PICKER_HINT, Tone};
use crate::{
    custom_wire::{CustomError, CustomReply},
    display::safe_text,
    modal::{ContextView, Modal, PickerKind},
    picker::{Item, Picker},
    provider_editor::{Outcome as EditorOutcome, ProviderEditor, Step as EditorStep},
    settings::{SettingsError, SettingsReply},
    settings_ui::{Interface, ModelRead, SettingsUi, Step as SettingsStep},
    transcript::Cell,
    transport::{
        Catalog, Control, ModelChange, ProviderModels, ProviderReadError, ProviderRow,
        SignInOutcome,
    },
    whale::Whale,
};
use crossterm::event::KeyEvent;

/// The `/providers` row that opens the custom-provider editor. Not a valid
/// provider ID, so it can never collide with one.
pub(super) const ADD_CUSTOM_PROVIDER: &str = "\u{0}add-custom-provider";

/// The frontend can present only one profile-scoped authorization at a time.
pub(super) struct AuthAttempt {
    pub(super) id: u64,
    pub(super) provider: String,
    pub(super) cancelling: bool,
}

#[derive(Default)]
pub(super) enum ProviderRead {
    #[default]
    NotLoaded,
    Loading(u64),
    Ready,
    Failed(ProviderReadError),
}

/// Method labels of a sign-in flow, for the provider list.
fn method_labels(sign_in: &crate::transport::SignIn, takes_key: bool) -> String {
    sign_in
        .methods
        .iter()
        .filter(|(id, _)| !(takes_key && id == "api-key"))
        .map(|(_, label)| label.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The credential reference Harness derives for a route that records none;
/// the same rule as dshline and the web Models page.
pub fn derived_reference(provider: &str) -> Option<String> {
    let mut name = String::new();
    for ch in provider.to_uppercase().chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            name.push(ch);
        } else if !name.ends_with('_') || name.is_empty() {
            name.push('_');
        }
    }
    let candidate = format!("{name}_API_KEY");
    let valid = candidate
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_');
    valid.then_some(candidate)
}

impl App {
    pub(super) fn queue_custom(&mut self, calls: Vec<(u64, crate::custom_wire::CustomCall)>) {
        for (request_id, call) in calls {
            self.effects
                .push(Effect::Control(Control::Custom { request_id, call }));
        }
    }

    /// Why a custom-provider write must wait. Browsing and drafting never do.
    fn custom_write_gate(&self) -> Option<String> {
        if !self.bridge {
            Some("The Harness bridge is not connected".into())
        } else if !matches!(self.provider_read, ProviderRead::Ready) {
            Some("Provider data is refreshing · save when it settles".into())
        } else if self.busy() {
            Some("A turn is running · save when it finishes (draft kept)".into())
        } else if self.model_change == ModelChange::Pending {
            Some("Waiting for the model switch".into())
        } else {
            None
        }
    }

    fn sync_editor_gate(&mut self) {
        let gate = self.custom_write_gate();
        if let Some(Modal::ProviderEditor(editor)) = &mut self.modal {
            editor.set_gate(gate);
        }
    }

    pub(super) fn open_provider_editor(&mut self, provider: Option<&str>) -> Option<Effect> {
        let (mut editor, step) = ProviderEditor::open(provider);
        editor.set_gate(self.custom_write_gate());
        self.modal = Some(Modal::ProviderEditor(Box::new(editor)));
        self.editor_step(step)
    }

    pub(super) fn editor_step(&mut self, step: EditorStep) -> Option<Effect> {
        match step {
            EditorStep::Stay => {}
            EditorStep::Send(calls) => {
                self.arm_model_fence(&calls);
                self.queue_custom(calls);
            }
            EditorStep::Close => self.modal = None,
            EditorStep::CloseAfter(calls) => {
                self.modal = None;
                self.queue_custom(calls);
            }
            EditorStep::Done(outcome) => {
                self.modal = None;
                self.custom_done(outcome);
                return self.open_providers();
            }
        }
        None
    }

    /// Fence prompt admission before sending a write that may remove the
    /// selected route, so no prompt can reach it between Harness applying the
    /// removal and the reply arriving here.
    pub(super) fn arm_model_fence(&mut self, calls: &[(u64, crate::custom_wire::CustomCall)]) {
        use crate::custom_wire::CustomCall;
        if self.model_fence.is_some() {
            return;
        }
        let route = self.info.model.clone();
        let Some((provider, model)) = route.split_once('/') else {
            return;
        };
        let at_risk = calls.iter().find(|(_, call)| match call {
            CustomCall::Remove {
                provider: target, ..
            } => target == provider,
            CustomCall::Save(save) => {
                !save.create
                    && save.provider == provider
                    && save.models.as_ref().is_some_and(|models| {
                        !models
                            .iter()
                            .any(|edit| edit.id == model && edit.from.as_deref() == Some(model))
                    })
            }
            _ => false,
        });
        if let Some((request_id, _)) = at_risk {
            self.model_fence = Some(route);
            self.fence_write = Some(*request_id);
            self.model_change = ModelChange::Unconfirmed;
            self.effects
                .push(Effect::Control(Control::FenceModel { armed: true }));
        }
    }

    /// Keep the fence when Harness removed the selected route (or the outcome
    /// is unknown); lift it when the guarded write did not happen. A route
    /// removed by a write this frontend did not predict is fenced now.
    pub(super) fn settle_model_fence(
        &mut self,
        request_id: u64,
        result: &Result<crate::custom_wire::CustomReply, crate::custom_wire::CustomError>,
    ) {
        use crate::custom_wire::{CustomReply, SaveOutcome};
        let route = self.info.model.clone();
        let removed = match result {
            Ok(CustomReply::Saved(
                SaveOutcome::Saved { removed_routes, .. }
                | SaveOutcome::Partial { removed_routes, .. },
            ))
            | Ok(CustomReply::Removed { removed_routes, .. }) => removed_routes.contains(&route),
            _ => false,
        };
        let guarded = self.fence_write == Some(request_id);
        if guarded {
            self.fence_write = None;
        }
        if removed {
            if self.model_fence.is_none() {
                self.model_change = ModelChange::Unconfirmed;
                self.effects
                    .push(Effect::Control(Control::FenceModel { armed: true }));
            }
            self.model_fence = Some(route.clone());
            self.push(Cell::Notice(format!(
                "{} is no longer configured · choose a model with /model before sending",
                safe_text(&route)
            )));
        } else if guarded && !matches!(result, Err(error) if error.unconfirmed) {
            self.model_fence = None;
            self.effects
                .push(Effect::Control(Control::FenceModel { armed: false }));
        }
    }

    /// The reply to a write whose editor was closed first: report it, since
    /// nobody else will, and refresh what it may have changed.
    pub(super) fn custom_detached_reply(
        &mut self,
        result: Result<crate::custom_wire::CustomReply, crate::custom_wire::CustomError>,
    ) {
        use crate::custom_wire::{CustomReply, SaveOutcome};
        let (message, tone) = match result {
            Ok(CustomReply::Saved(SaveOutcome::Saved { .. })) => {
                ("Custom provider saved".to_owned(), Tone::Info)
            }
            Ok(CustomReply::Saved(SaveOutcome::Partial { error, .. })) => (
                format!("Custom provider settings saved, but the key was not stored: {error}"),
                Tone::Error,
            ),
            Ok(CustomReply::Saved(SaveOutcome::Conflict { .. }))
            | Ok(CustomReply::RemoveConflict { .. }) => (
                "Custom provider not changed: settings changed elsewhere".to_owned(),
                Tone::Warning,
            ),
            Ok(CustomReply::Saved(SaveOutcome::Confirm(_))) => (
                "Custom provider not saved: Harness asked for a confirmation".to_owned(),
                Tone::Warning,
            ),
            Ok(CustomReply::Removed { .. }) => ("Custom provider removed".to_owned(), Tone::Info),
            Ok(CustomReply::KeyCleared(message)) => (message, Tone::Info),
            Ok(_) => return,
            Err(error) if error.unconfirmed => (
                format!(
                    "Custom provider change unconfirmed: {} · reopen /providers to check",
                    error.message
                ),
                Tone::Error,
            ),
            Err(error) => (
                format!("Custom provider change failed: {}", error.message),
                Tone::Error,
            ),
        };
        self.notify(safe_text(&message), tone);
        self.models.clear();
        let refresh = self.request_providers();
        self.effects.push(refresh);
    }

    /// Harness acknowledged a custom-provider change. The session's model is
    /// never switched here; `/model` stays the way to choose one.
    fn custom_done(&mut self, outcome: EditorOutcome) {
        self.models.clear();
        self.push(Cell::Notice(safe_text(&outcome.message)));
        self.viewport.follow_tail();
    }

    fn provider_items(&self) -> Vec<Item> {
        // Offered once there is a directory to add to, so loading and failed
        // reads still read as such.
        if self.providers.is_empty() && !matches!(self.provider_read, ProviderRead::Ready) {
            return Vec::new();
        }
        let mut items = vec![Item {
            search: String::new(),
            label: "+ Add custom provider".into(),
            badge: None,
            detail: if self.bridge {
                "a gateway or local server Harness should route to".into()
            } else {
                "needs the Harness bridge".into()
            },
            value: ADD_CUSTOM_PROVIDER.into(),
        }];
        items.extend(self.provider_rows());
        items
    }

    fn provider_rows(&self) -> Vec<Item> {
        let mut rows: Vec<_> = self.providers.iter().collect();
        let rank = |row: &&ProviderRow| match row.state.as_str() {
            "active" => 0,
            "configured" => 1,
            _ => 2,
        };
        rows.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.provider.cmp(&b.provider)));
        rows.into_iter()
            .map(|row| {
                let mut facts = Vec::new();
                if row.custom {
                    facts.push("custom".to_owned());
                }
                // An "API key" method is the same thing as the key field; only
                // real sign-ins (OAuth, device codes) are worth listing.
                if let Some(sign_in) = &row.sign_in {
                    let methods = method_labels(sign_in, row.takes_key);
                    match sign_in.signed_in {
                        Some(true) => facts.push("signed in".to_owned()),
                        _ if !methods.is_empty() => facts.push(format!("sign in: {methods}")),
                        _ => {}
                    }
                }
                match (&row.key_ref, row.key_configured) {
                    (Some(reference), Some(true)) => facts.push(format!("key {reference} set")),
                    (Some(reference), _) => facts.push(format!("key {reference} missing")),
                    (None, _) if row.takes_key && !row.env_auth.is_empty() => {
                        facts.push(format!("API key ({})", row.env_auth[0]))
                    }
                    _ => {}
                }
                if let Some(error) = &row.error {
                    facts.push(error.clone());
                }
                let label = if row.display_name.is_empty() || row.display_name == row.provider {
                    row.provider.clone()
                } else {
                    format!("{} ({})", row.provider, row.display_name)
                };
                Item {
                    search: String::new(),
                    label,
                    badge: match row.state.as_str() {
                        "active" => Some(("active".into(), Tone::Info)),
                        "configured" => Some(("configured".into(), Tone::Warning)),
                        _ => None,
                    },
                    detail: facts.join(" · "),
                    value: row.provider.clone(),
                }
            })
            .collect()
    }

    pub(super) fn provider_actions(&self, provider: &str) -> Vec<Item> {
        let Some(row) = self.providers.iter().find(|row| row.provider == provider) else {
            return Vec::new();
        };
        let item = |label: String, detail: String, value: String| Item {
            search: String::new(),
            label,
            badge: None,
            detail,
            value,
        };
        let mut items = Vec::new();
        if self
            .signing_in
            .as_ref()
            .is_some_and(|active| active.provider == provider && !active.cancelling)
        {
            items.push(item(
                "Cancel sign-in".into(),
                format!("stop the pending sign-in to {provider}"),
                "cancel-signin".into(),
            ));
        }
        if row.custom {
            items.push(item(
                "Edit provider".into(),
                "endpoint, protocol, key and models".into(),
                "edit-custom".into(),
            ));
        }
        if row.state == "active" {
            items.push(item(
                "Choose a model".into(),
                format!("models served by {provider}"),
                "models".into(),
            ));
        }
        // The editor owns every change to a custom route, with its guards.
        if !matches!(self.provider_read, ProviderRead::Ready) || row.custom {
            return items;
        }
        if let Some(sign_in) = &row.sign_in {
            for (id, label) in &sign_in.methods {
                if id == "api-key" && row.takes_key {
                    continue;
                }
                items.push(item(
                    format!("Sign in · {label}"),
                    sign_in.label.clone(),
                    format!("signin:{id}"),
                ));
            }
            if sign_in.signed_in == Some(true) {
                items.push(item(
                    "Forget sign-in".into(),
                    "deletes the local record; the issuer is not told".into(),
                    "forget".into(),
                ));
            }
        }
        // OAuth-only providers (openai-codex) take no key unless one is recorded,
        // matching Harness's own Models page.
        let oauth_only = row.key_ref.is_none()
            && row.env_auth.is_empty()
            && row
                .sign_in
                .as_ref()
                .is_some_and(|sign_in| sign_in.methods.iter().all(|(id, _)| id != "api-key"));
        if row.takes_key && !oauth_only {
            let reference = row
                .key_ref
                .clone()
                .or_else(|| derived_reference(provider))
                .unwrap_or_default();
            // Choosing it is the consent the bridge asks for, so it names everyone.
            let whose = match row.key_shared_with.as_slice() {
                [] => String::new(),
                others => format!(" for {provider}, {}", others.join(", ")),
            };
            items.push(item(
                format!("Set API key{whose}"),
                format!("stored by Harness as {reference}"),
                "setkey".into(),
            ));
            if row.key_configured == Some(true) {
                items.push(item(
                    format!("Clear API key{whose}"),
                    format!("unset {reference}"),
                    "clearkey".into(),
                ));
            }
        }
        if row.addressable && row.state == "dormant" {
            items.push(item(
                "Activate route".into(),
                "add its profile to your settings".into(),
                "activate".into(),
            ));
        }
        if row.addressable && row.state != "dormant" {
            items.push(item(
                "Remove route".into(),
                "remove its profile from your settings".into(),
                "deactivate".into(),
            ));
        }
        items
    }

    pub fn sign_in_status(&self) -> Option<&'static str> {
        self.signing_in.as_ref().map(|active| {
            if active.cancelling {
                "Cancelling sign-in…"
            } else {
                "Sign-in pending · Esc cancel"
            }
        })
    }

    /// Puts a sign-in attempt in flight without an interaction panel, for
    /// tests of the pending-sign-in lifecycle guards.
    #[cfg(test)]
    pub(crate) fn set_pending_sign_in(&mut self) {
        self.auth_sequence += 1;
        self.signing_in = Some(AuthAttempt {
            id: self.auth_sequence,
            provider: "fixture".into(),
            cancelling: false,
        });
    }

    pub(super) fn accepts_auth_input(&self, attempt: u64) -> bool {
        self.signing_in
            .as_ref()
            .is_some_and(|active| active.id == attempt && !active.cancelling)
    }

    fn clear_auth_prompts(&mut self, attempt: u64) {
        self.interactions.retain(|interaction| {
            interaction
                .auth_prompt()
                .is_none_or(|(id, _)| id != attempt)
        });
    }

    fn refresh_auth_actions(&mut self) {
        if let Some(PickerKind::ProviderActions(provider)) = self.picker_kind() {
            self.set_picker_items(self.provider_actions(provider));
        }
    }

    pub(super) fn finish_sign_in(&mut self, attempt: u64) -> Option<AuthAttempt> {
        if self.signing_in.as_ref()?.id != attempt {
            return None;
        }
        let active = self.signing_in.take();
        self.clear_auth_prompts(attempt);
        self.refresh_auth_actions();
        active
    }

    fn sign_in_disconnected(&mut self) {
        if let Some(attempt) = self.signing_in.as_ref().map(|active| active.id) {
            self.finish_sign_in(attempt);
            self.push(Cell::Error(
                "Sign-in connection lost; outcome unknown.".into(),
            ));
        }
    }

    /// Shared reaction to losing the Harness attachment: stop presenting the
    /// retired connection's reasoning/context and in-flight provider, review
    /// and Work state. The caller owns connection/session fields, submission
    /// fences, bridge-only catalog cleanup and its own notices.
    pub(super) fn teardown_attachment(&mut self, provider_error: ProviderReadError) {
        self.reasoning_cycle = None;
        self.reasoning_flash = None;
        self.context = None;
        self.context_refresh_after = false;
        self.clear_cache();
        if let Some(view) = self.modal.as_mut().and_then(Modal::main_cache) {
            *view = ContextView::row("Cache", "unavailable · Harness bridge disconnected.");
        }
        self.sign_in_disconnected();
        self.set_provider_read(ProviderRead::Failed(provider_error));
        if let Some(Modal::Review(review)) = &mut self.modal {
            review.disconnect();
        }
        if let Some(Modal::Work(ui)) = &mut self.modal {
            ui.disconnect();
        }
        self.reset_work();
    }

    pub(super) fn cancel_sign_in(&mut self, attempt: u64) -> Option<Effect> {
        let active = self.signing_in.as_mut()?;
        if active.id != attempt || active.cancelling {
            return None;
        }
        active.cancelling = true;
        self.clear_auth_prompts(attempt);
        self.refresh_auth_actions();
        Some(Effect::Control(Control::CancelSignIn { attempt }))
    }

    pub(super) fn model_items(&self, providers: &[ProviderModels], current: &str) -> Vec<Item> {
        let mut items = Vec::new();
        for entry in providers {
            if let Some(error) = &entry.error {
                items.push(Item {
                    search: String::new(),
                    label: entry.provider.clone(),
                    badge: Some(("unavailable".into(), Tone::Error)),
                    detail: error.clone(),
                    value: String::new(),
                });
            }
            for (id, name) in &entry.models {
                let route = format!("{}/{id}", entry.provider);
                items.push(Item {
                    search: String::new(),
                    badge: (route == current).then(|| ("current".into(), Tone::Info)),
                    detail: if name == id {
                        String::new()
                    } else {
                        name.clone()
                    },
                    label: route.clone(),
                    value: route,
                });
            }
        }
        items
    }

    pub(super) fn open_providers(&mut self) -> Option<Effect> {
        self.open_picker(
            PickerKind::Providers,
            Picker::new("Providers", "", "").steady(),
        );
        self.refresh_open_providers()
    }

    pub(super) fn open_settings(&mut self) -> Option<Effect> {
        let (mut ui, step) = SettingsUi::open();
        ui.interface = Interface {
            mouse: self.mouse.mode,
            scroll_rows: self.viewport.wheel_rows,
            whale: self.whale_enabled,
            agents: self.agent_list.enabled,
        };
        ui.set_models(&self.models, ModelRead::Cached);
        self.modal = Some(Modal::Settings(Box::new(ui)));
        self.settings_step(step)
    }

    pub(super) fn settings_step(&mut self, step: SettingsStep) -> Option<Effect> {
        match step {
            SettingsStep::Stay => None,
            SettingsStep::Close => {
                self.dismiss_modal();
                None
            }
            SettingsStep::Send { request_id, call } => {
                Some(Effect::Control(Control::Settings { request_id, call }))
            }
            SettingsStep::ListModels => Some(Effect::Control(Control::Models)),
            SettingsStep::Prefer(values) => {
                if values.mouse != self.mouse.mode {
                    self.mouse.mode = values.mouse;
                    self.mouse.rest();
                    self.prefer("mouse", values.mouse.id());
                }
                if values.scroll_rows != self.viewport.wheel_rows {
                    self.viewport.wheel_rows = values.scroll_rows;
                    self.prefer("scroll_rows", values.scroll_rows);
                }
                if values.agents != self.agent_list.enabled {
                    self.show_agent_list(values.agents);
                }
                if values.whale != self.whale_enabled {
                    self.whale_enabled = values.whale;
                    if values.whale {
                        // Preview it once the menu closes, on an empty page.
                        self.whale = Whale::start();
                    }
                    self.prefer("whale", values.whale);
                }
                None
            }
        }
    }

    pub(super) fn refresh_open_providers(&mut self) -> Option<Effect> {
        if matches!(self.provider_read, ProviderRead::Loading(_)) {
            self.update_provider_picker();
            return None;
        }
        Some(self.request_providers())
    }

    pub(super) fn request_providers(&mut self) -> Effect {
        self.provider_request += 1;
        let request_id = self.provider_request;
        self.set_provider_read(ProviderRead::Loading(request_id));
        Effect::Control(Control::Providers { request_id })
    }

    pub(super) fn set_provider_read(&mut self, state: ProviderRead) {
        self.provider_read = state;
        if !matches!(self.provider_read, ProviderRead::Ready)
            && matches!(self.modal, Some(Modal::Secret { .. }))
        {
            self.modal = None;
            self.notify(
                "Provider data changed; reopen /providers to set a key",
                Tone::Warning,
            );
        }
        self.update_provider_picker();
    }

    pub(super) fn update_provider_picker(&mut self) {
        let Some(kind @ (PickerKind::Providers | PickerKind::ProviderActions(_))) =
            self.picker_kind().cloned()
        else {
            return;
        };
        let (items, ready_hint, ready_empty) = match &kind {
            PickerKind::Providers => (
                self.provider_items(),
                "Enter actions · F5 refresh · Esc close",
                "Harness advertised no providers",
            ),
            PickerKind::ProviderActions(provider) => (
                self.provider_actions(provider),
                "Enter run · F5 refresh · Esc close",
                if self.providers.iter().any(|row| row.provider == *provider) {
                    "No actions available for this provider"
                } else {
                    "This provider is no longer listed by Harness"
                },
            ),
            _ => unreachable!(),
        };
        let (hint, empty) = match &self.provider_read {
            ProviderRead::Ready => (ready_hint.to_owned(), ready_empty.to_owned()),
            ProviderRead::Loading(_) | ProviderRead::NotLoaded => (
                if self.providers.is_empty() {
                    "Loading providers from Harness…".into()
                } else {
                    "Cached rows · refreshing providers…".into()
                },
                "Loading providers from Harness…".into(),
            ),
            ProviderRead::Failed(error) => {
                let reason = match error {
                    ProviderReadError::BridgeUnavailable => "Harness bridge is not connected",
                    ProviderReadError::BridgeDisconnected => "Harness bridge disconnected",
                    ProviderReadError::RuntimeDisconnected => "Harness SDK disconnected",
                    ProviderReadError::TimedOut => "timed out waiting for Harness",
                    ProviderReadError::Request(message) => message,
                    ProviderReadError::InvalidResponse => "invalid reply from Harness",
                };
                let empty = format!("Could not load providers: {reason}");
                let hint = if self.providers.is_empty() {
                    "F5 retry · Esc close".into()
                } else {
                    format!("Stale cached rows · F5 retry · {reason}")
                };
                (hint, empty)
            }
        };
        self.update_catalog_picker(kind, Some(items), &hint, &empty);
    }

    pub(super) fn open_models(&mut self, filter: &str) -> Option<Effect> {
        let kind = match self.agent_view() {
            Some(view) => PickerKind::AgentModels(view.target().child_id.clone()),
            None => {
                self.supersede_reasoning_cycle();
                PickerKind::Models
            }
        };
        let current = self.route_in(&kind).to_owned();
        let mut picker = Picker::new(
            "Models",
            "Refreshing models from Harness…",
            "Loading models from Harness…",
        )
        .with_items(self.model_items(&self.models, &current))
        .steady();
        picker.paste(filter);
        self.open_picker(kind, picker);
        Some(Effect::Control(Control::Models))
    }

    /// The route in force for a picker of models, as Harness spells it.
    fn route_in(&self, kind: &PickerKind) -> &str {
        match kind {
            PickerKind::AgentModels(_) => {
                let view = self.agent_view();
                view.and_then(|view| view.facts().route())
                    .unwrap_or_default()
            }
            _ => &self.info.model,
        }
    }

    /// The open picker of models, the main agent's or a subagent's.
    pub(super) fn models_picker(&self) -> Option<PickerKind> {
        self.picker_kind()
            .filter(|kind| matches!(kind, PickerKind::Models | PickerKind::AgentModels(_)))
            .cloned()
    }

    pub(super) fn update_catalog_picker(
        &mut self,
        kind: PickerKind,
        items: Option<Vec<Item>>,
        hint: &str,
        empty: &str,
    ) {
        if let Some(Modal::Picker {
            picker,
            kind: current,
        }) = &mut self.modal
            && *current == kind
        {
            if let Some(items) = items {
                picker.set_items(items);
            }
            picker.hint = safe_text(hint);
            picker.empty = safe_text(empty);
        }
    }

    pub(super) fn editor_modal_key(&mut self, key: KeyEvent) -> Option<Effect> {
        self.sync_editor_gate();
        if let Some(Modal::ProviderEditor(editor)) = &mut self.modal {
            let step = editor.key(key);
            return self.editor_step(step);
        }
        self.sync_tool_inspector_hint();
        None
    }

    pub(super) fn settings_modal_key(&mut self, key: KeyEvent) -> Option<Effect> {
        if let Some(Modal::Settings(ui)) = &mut self.modal {
            let step = ui.key(key);
            return self.settings_step(step);
        }
        self.sync_tool_inspector_hint();
        None
    }

    pub(super) fn settings_replied(
        &mut self,
        request_id: u64,
        result: Result<SettingsReply, SettingsError>,
    ) {
        let awaited = matches!(&self.modal, Some(Modal::Settings(ui)) if ui.awaits(request_id));
        if awaited {
            let step = match &mut self.modal {
                Some(Modal::Settings(ui)) => ui.apply(request_id, result),
                _ => SettingsStep::Stay,
            };
            if let Some(effect) = self.settings_step(step) {
                self.effects.push(effect);
            }
        } else if let Some(index) = self
            .settings_detached
            .iter()
            .position(|id| *id == request_id)
        {
            self.settings_detached.remove(index);
            let (message, warning) = crate::settings::detached_notice(&result);
            self.notify(message, if warning { Tone::Warning } else { Tone::Info });
        }
    }

    pub(super) fn custom_replied(
        &mut self,
        request_id: u64,
        result: Result<CustomReply, CustomError>,
    ) {
        self.settle_model_fence(request_id, &result);
        if self.custom_detached == Some(request_id) {
            self.custom_detached = None;
            self.custom_detached_reply(result);
            return;
        }
        if let Some(Modal::ProviderEditor(editor)) = &mut self.modal {
            let step = editor.apply(request_id, result);
            if let Some(effect) = self.editor_step(step) {
                self.effects.push(effect);
            }
        }
    }

    pub(super) fn providers_listed(
        &mut self,
        request_id: u64,
        result: Result<Vec<ProviderRow>, ProviderReadError>,
    ) {
        if matches!(self.provider_read, ProviderRead::Loading(id) if id == request_id) {
            let state = match result {
                Ok(rows) => {
                    self.providers = rows;
                    ProviderRead::Ready
                }
                Err(error) => ProviderRead::Failed(error),
            };
            self.set_provider_read(state);
        }
    }

    pub(super) fn models_listed(&mut self, mut catalog: Catalog<Vec<ProviderModels>>) {
        let hint = if matches!(catalog, Catalog::Partial(_)) {
            "Loading other providers…"
        } else {
            MODEL_PICKER_HINT
        };
        if let Catalog::Partial(providers) = &mut catalog {
            let reported: std::collections::HashSet<_> =
                providers.iter().map(|row| row.provider.as_str()).collect();
            let remaining: Vec<_> = self
                .models
                .drain(..)
                .filter(|row| !reported.contains(row.provider.as_str()))
                .collect();
            providers.extend(remaining);
        }
        let read = match &catalog {
            Catalog::Partial(_) => ModelRead::Loading,
            Catalog::Ready(_) => ModelRead::Ready,
            Catalog::Failed(error) => ModelRead::Failed(error.clone()),
        };
        match catalog {
            Catalog::Partial(providers) | Catalog::Ready(providers) => {
                self.models = providers;
                if let Some(kind) = self.models_picker() {
                    let items = self.model_items(&self.models, self.route_in(&kind));
                    self.update_catalog_picker(
                        kind,
                        Some(items),
                        hint,
                        "No models advertised · check /providers",
                    );
                }
            }
            Catalog::Failed(error) => {
                // Cached rows stay browsable, labeled stale like the
                // provider picker; an empty picker offers a retry.
                let hint = if self.models.is_empty() {
                    format!("F5 retry · Esc close · {error}")
                } else {
                    format!("Stale cached rows · F5 retry · {error}")
                };
                if let Some(kind) = self.models_picker() {
                    self.update_catalog_picker(kind, None, &hint, &error);
                }
            }
        }
        if let Some(Modal::Settings(ui)) = &mut self.modal {
            ui.set_models(&self.models, read);
        }
    }

    pub(super) fn auth_noticed(
        &mut self,
        attempt: u64,
        message: &str,
        url: Option<String>,
        code: Option<String>,
    ) {
        if !self.accepts_auth_input(attempt) {
            return;
        }
        let mut text = safe_text(message);
        if let Some(url) = url.filter(|url| !url.is_empty()) {
            let url = safe_text(&url);
            text.push_str(&format!(
                "\n{url}\n(link copied to your clipboard where the terminal allows it)"
            ));
            self.effects.push(Effect::Copy(url));
        }
        if let Some(code) = code.filter(|code| !code.is_empty()) {
            text.push_str(&format!("\ncode {}", safe_text(&code)));
        }
        self.push(Cell::Notice(text));
        self.viewport.follow_tail();
    }

    pub(super) fn sign_in_done(&mut self, attempt: u64, result: Result<SignInOutcome, String>) {
        let Some(active) = self.finish_sign_in(attempt) else {
            return;
        };
        self.push(match &result {
            Ok(SignInOutcome::Authorized) if active.cancelling => {
                Cell::Notice("Sign-in completed before cancellation; no route activated.".into())
            }
            Ok(SignInOutcome::Authorized) => Cell::Notice("Signed in.".into()),
            Ok(SignInOutcome::Cancelled) => Cell::Notice("Sign-in cancelled.".into()),
            Err(message) => Cell::Error(format!("Sign-in failed: {}", safe_text(message))),
        });
        self.viewport.follow_tail();
        if result == Ok(SignInOutcome::Authorized) {
            self.models.clear();
            if !active.cancelling
                && matches!(self.provider_read, ProviderRead::Ready)
                && self.providers.iter().any(|row| {
                    row.provider == active.provider && row.addressable && row.state == "dormant"
                })
            {
                self.effects.push(Effect::Control(Control::Activate {
                    provider: active.provider,
                }));
            }
            let refresh = self.request_providers();
            self.effects.push(refresh);
        }
    }

    pub(super) fn sign_in_control_failed(&mut self, attempt: u64, cancel: bool, message: &str) {
        if (!cancel && !self.accepts_auth_input(attempt)) || self.finish_sign_in(attempt).is_none()
        {
            return;
        }
        let failure = if cancel {
            "Could not cancel sign-in; outcome unknown"
        } else {
            "Could not answer sign-in prompt"
        };
        self.push(Cell::Error(format!("{failure}: {}", safe_text(message))));
        if !cancel {
            // The flow may still be waiting; withdraw it before allowing a retry.
            self.effects
                .push(Effect::Control(Control::CancelSignIn { attempt }));
        }
    }
}
