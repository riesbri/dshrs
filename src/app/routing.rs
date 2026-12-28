//! The model route and reasoning effort shown for the attached session.

use super::{App, Connection, Effect, InfoFor, REFRESHING_CONTEXT, Tone};
use crate::{
    display::safe_text,
    modal::{Modal, PickerKind},
    picker::Item,
    transcript::Cell,
    transport::{Control, ModelChange, SessionInfo},
};
use std::time::{Duration, Instant};

/// How long a confirmed Shift+Tab change tints the composer.
pub(super) const REASONING_FLASH: Duration = Duration::from_secs(1);

/// How long a successful selection acknowledgement may take to produce the
/// confirming model/selection event before the Shift+Tab latch is released.
pub(super) const REASONING_CONFIRM: Duration = Duration::from_secs(1);

pub(super) struct ReasoningCycle {
    pub(super) route: String,
    pub(super) effort: String,
    /// Set when Harness acknowledges the selection; without a confirming
    /// event, the latch is released at this deadline.
    pub(super) confirm_by: Option<Instant>,
}

/// Who reports a route or effort to the frontend.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RouteSource {
    /// A Harness `model/selection` (live or replayed) or `/model` result.
    Event,
    /// The route read after a reopen or the retained choice reapplied to a
    /// fresh session: a display correction, never a switch.
    Correction,
}

fn effort_badge(is_current: bool, is_default: bool) -> Option<(String, Tone)> {
    match (is_current, is_default) {
        (true, true) => Some(("current · default".into(), Tone::Info)),
        (true, false) => Some(("current".into(), Tone::Info)),
        (false, true) => Some(("default".into(), Tone::Warning)),
        (false, false) => None,
    }
}

/// The reasoning picker's rows for `info`'s model, `current` badged.
pub(super) fn effort_items(info: &SessionInfo, current: &str) -> Vec<Item> {
    let mut items: Vec<Item> = info
        .efforts
        .iter()
        .map(|(id, name, description)| Item {
            search: String::new(),
            label: name.clone(),
            badge: effort_badge(
                id == current,
                info.default_effort.as_deref() == Some(id.as_str()),
            ),
            detail: description.clone(),
            value: id.clone(),
        })
        .collect();
    items.push(Item {
        search: String::new(),
        label: "Default".into(),
        badge: (current == "default").then(|| ("current".into(), Tone::Info)),
        detail: "Whatever the provider does when nothing is set".into(),
        value: "default".into(),
    });
    items
}

/// The next advertised effort after `current`, in the model's own order.
/// With no explicit current effort, prefer `low`, then the first active level
/// (never `off` merely as a fallback). A current level that is no longer
/// advertised is treated like an unset one.
pub(super) fn next_effort(current: Option<&str>, efforts: &[String]) -> Option<String> {
    if efforts.is_empty() {
        return None;
    }
    if let Some(current) = current
        && let Some(index) = efforts.iter().position(|effort| effort == current)
    {
        return Some(efforts[(index + 1) % efforts.len()].clone());
    }
    efforts
        .iter()
        .find(|effort| effort.eq_ignore_ascii_case("low"))
        .or_else(|| {
            efforts
                .iter()
                .find(|effort| !effort.eq_ignore_ascii_case("off"))
        })
        .or_else(|| efforts.first())
        .cloned()
}

impl App {
    /// Adopt Harness's route for the attached session.
    pub(super) fn set_route(&mut self, model: String, source: RouteSource) {
        let route_changed = model != self.info.model;
        // A replayed selection and startup route correction are not a
        // live user switch, so they do not invalidate a session's
        // recorded occupancy.
        let live_route_change = source == RouteSource::Event
            && route_changed
            && self.connection == Connection::Ready
            && !self.replaying
            && !self.info.model.is_empty();
        let efforts_open = route_changed && self.picker_kind() == Some(&PickerKind::Efforts);
        if route_changed {
            // A pending Shift+Tab belongs to the previous route.
            self.supersede_reasoning_cycle();
        }
        if live_route_change {
            // An open reasoning picker belongs to the previous route;
            // its rows and current badge would misrepresent this one.
            if efforts_open {
                self.modal = None;
            }
            self.notify(
                if efforts_open {
                    format!("Model: {model} · /reasoning to reopen")
                } else {
                    format!("Model: {model}")
                },
                Tone::Info,
            );
        }
        self.info.model = model;
        if !route_changed {
            return;
        }
        if source == RouteSource::Correction {
            // The display was wrong, not the session: recorded occupancy and
            // in-flight reads belong to this route. Re-read rather than wipe,
            // so a failed read leaves the footer as it was. An open reasoning
            // picker stays and is refreshed for this route in place.
            if efforts_open {
                self.refresh_effort_badges();
                if let Some(effect) = self.ask_info(InfoFor::ReasoningRefresh) {
                    self.effects.push(effect);
                }
            }
            // An open dashboard shows the previous route's detail; re-read it
            // whether or not the footer meter is on. Its newer sequence
            // supersedes older reads, and the meter follows it.
            if self.modal.as_mut().and_then(Modal::main_context).is_some()
                && self.bridge
                && self.connection == Connection::Ready
            {
                let seq = self.next_context_seq();
                let cache_seq = self.next_cache_seq();
                if let Some(effect) = self.ask_info(InfoFor::Context {
                    seq,
                    cache_seq,
                    verified: self.context_verified,
                }) {
                    if let Some(view) = self.modal.as_mut().and_then(Modal::main_context) {
                        view.note_first_once(REFRESHING_CONTEXT);
                    }
                    self.effects.push(effect);
                }
            }
            self.refresh_context();
            return;
        }
        let cancelled_context = self
            .info_for
            .values()
            .any(|purpose| matches!(purpose, InfoFor::Context { .. }));
        self.context = None;
        self.context_refresh_after = false;
        self.info_for.retain(|_, purpose| {
            !matches!(
                purpose,
                InfoFor::Context { .. } | InfoFor::ContextMeter { .. }
            )
        });
        if self.modal.as_mut().and_then(Modal::main_context).is_some() {
            self.modal = None;
        }
        if cancelled_context {
            self.notify(
                "Model changed while reading context · /context again",
                Tone::Warning,
            );
        }
        if live_route_change {
            // Harness records route capacity only when the next
            // request is prepared. Until then a read still returns
            // the retired route's capacity and pressure, so the
            // footer must show nothing rather than that pair.
            self.context_verified = false;
            self.context_turn_started = false;
            self.context_turn_saw_activity = false;
        }
    }

    /// Adopt Harness's reasoning effort.
    pub(super) fn set_effort_value(&mut self, effort: Option<String>, source: RouteSource) {
        // Any authoritative effort change supersedes an outstanding
        // metadata read for an older Shift+Tab press.
        self.info_for
            .retain(|_, purpose| *purpose != InfoFor::ReasoningCycle);
        let confirmed = self.reasoning_cycle.as_ref().is_some_and(|cycle| {
            cycle.route == self.info.model && Some(cycle.effort.as_str()) == effort.as_deref()
        });
        if confirmed {
            self.reasoning_cycle = None;
            if self.connection == Connection::Ready && !self.replaying {
                self.reasoning_flash = Some(Instant::now());
            }
        } else {
            // Another authoritative effort won; a later matching event
            // from this superseded press must not flash success.
            self.reasoning_cycle = None;
        }
        let announce =
            source == RouteSource::Event && self.connection == Connection::Ready && !self.replaying;
        if announce && effort != self.effort {
            let label = effort.as_deref().unwrap_or("provider default");
            self.notify(format!("Reasoning: {label}"), Tone::Info);
        }
        let changed = effort != self.effort;
        self.effort = effort;
        if changed && source == RouteSource::Correction {
            self.refresh_effort_badges();
        }
    }

    /// Moves the open reasoning picker's `current` badge to the effort now
    /// in force, keeping each row's `default` mark.
    fn refresh_effort_badges(&mut self) {
        let current = self.effort.clone().unwrap_or_else(|| "default".into());
        if let Some(Modal::Picker {
            picker,
            kind: PickerKind::Efforts,
        }) = &mut self.modal
        {
            for item in &mut picker.items {
                item.badge = if item.value == "default" {
                    (current == "default").then(|| ("current".into(), Tone::Info))
                } else {
                    effort_badge(
                        item.value == current,
                        self.efforts_default.as_deref() == Some(item.value.as_str()),
                    )
                };
            }
        }
    }

    /// A manual model or reasoning choice owns the next selection: drop any
    /// outstanding Shift+Tab read and its unconfirmed feedback state.
    pub(super) fn supersede_reasoning_cycle(&mut self) {
        self.reasoning_cycle = None;
        self.reasoning_flash = None;
        self.effort_change = false;
        self.info_for
            .retain(|_, purpose| *purpose != InfoFor::ReasoningCycle);
    }

    /// Whether there is a model to change; says so when there is not.
    pub(super) fn model_selected(&mut self) -> bool {
        let selected = self.info.model.contains('/');
        if !selected {
            self.notify("No model is selected yet", Tone::Warning);
        }
        selected
    }

    pub(super) fn set_effort(&mut self, wanted: &str) -> Option<Effect> {
        // A model switch still in flight keeps its own status.
        let effort_change = self.model_change != ModelChange::Pending || self.effort_change;
        self.supersede_reasoning_cycle();
        if !self.model_selected() {
            return None;
        }
        let route = self.info.model.clone();
        let effort = (wanted != "default").then(|| wanted.to_owned());
        self.effort_change = effort_change;
        Some(Effect::Control(Control::SelectModel { route, effort }))
    }

    /// Shift+Tab: read the current model's advertised levels, then select the
    /// next one through the same validated path as `/reasoning <effort>`.
    pub(super) fn cycle_reasoning(&mut self) -> Option<Effect> {
        if self.connection != Connection::Ready {
            self.notify("Wait for Harness to be ready.", Tone::Warning);
            return None;
        }
        if !self.bridge {
            self.notify("Reasoning changes need the Harness bridge", Tone::Warning);
            return None;
        }
        if self.cwd_pending {
            self.notify("Wait for /cd to finish · draft kept", Tone::Warning);
            return None;
        }
        // Presses made while one is being applied are dropped silently: the
        // confirmed level is the only feedback.
        if self.effort_change
            || self.reasoning_cycle.is_some()
            || self
                .info_for
                .values()
                .any(|purpose| *purpose == InfoFor::ReasoningCycle)
        {
            return None;
        }
        match self.model_change {
            ModelChange::Pending => {
                self.notify("Wait for the current model selection", Tone::Warning);
                return None;
            }
            ModelChange::Unconfirmed => {
                self.notify(
                    "Model not confirmed · reselect with /model · draft kept",
                    Tone::Warning,
                );
                return None;
            }
            ModelChange::Stable => {}
        }
        if self
            .info_for
            .values()
            .any(|purpose| *purpose == InfoFor::Reasoning)
        {
            self.notify("Reading reasoning levels…", Tone::Info);
            return None;
        }
        self.ask_info(InfoFor::ReasoningCycle)
    }

    /// Validated, current-route effort ids from a session-info read.
    pub(super) fn reasoning_levels(&mut self, info: &SessionInfo) -> Option<Vec<String>> {
        // The capability lookup can finish after the model selection changes.
        if info
            .route
            .as_deref()
            .is_some_and(|route| route != self.info.model)
        {
            return None;
        }
        if info.efforts.is_empty() {
            self.push(Cell::Notice(if info.model_resolved {
                format!(
                    "{} advertises no reasoning levels.",
                    info.route
                        .as_deref()
                        .map(safe_text)
                        .unwrap_or_else(|| "This model".into())
                )
            } else {
                "Could not inspect this model's reasoning: the lookup failed. Try again.".into()
            }));
            self.viewport.follow_tail();
            return None;
        }
        Some(info.efforts.iter().map(|(id, _, _)| id.clone()).collect())
    }

    pub(super) fn route_corrected(&mut self, route: String, effort: Option<String>) {
        // Harness's route for the reopened session, read once it was
        // ready: the display was showing the launch route (or an older
        // replayed one). Not a user switch, so nothing is announced
        // and recorded occupancy stays valid for this session.
        let changed = route != self.info.model;
        self.set_route(route, RouteSource::Correction);
        // An agreeing read leaves a Shift+Tab press in flight alone.
        if changed || effort != self.effort {
            self.set_effort_value(effort, RouteSource::Correction);
        }
    }

    pub(super) fn model_changed(&mut self, change: ModelChange) {
        if change == ModelChange::Unconfirmed {
            self.reasoning_cycle = None;
        } else if change == ModelChange::Stable
            && let Some(cycle) = &mut self.reasoning_cycle
            && cycle.confirm_by.is_none()
        {
            // The request may have been successful with no event. Keep
            // a short window for the confirming event, then release.
            cycle.confirm_by = Some(Instant::now() + REASONING_CONFIRM);
        }
        self.model_change = change;
        if change != ModelChange::Pending {
            self.effort_change = false;
        }
        // The SDK reports Stable only once its fence is lifted.
        if change == ModelChange::Stable && self.fence_write.is_none() {
            self.model_fence = None;
        }
    }
}
