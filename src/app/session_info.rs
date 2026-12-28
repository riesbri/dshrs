//! Reads of session information: context and cache meters, dashboards and inspection panels.

use super::{
    App, Connection, Effect, PermissionChange, ReasoningCycle, Tone, display_todos, effort_items,
    next_effort,
};
use crate::{
    display::safe_text,
    inspection::{Inspection, Kind as InspectionKind},
    modal::{ContextRow, ContextView, Modal, PickerKind},
    picker::{Item, Picker},
    tokens,
    transcript::Cell,
    transport::{Control, ModelChange, SessionInfo, SessionUsage},
};
use std::time::Instant;

/// Footer widths below which graphical, then all occupancy forms are withheld.
const CONTEXT_COMPACT_WIDTH: usize = 60;

const CONTEXT_FULL_WIDTH: usize = 100;

/// Graphical meter lengths, tried before the text-only `ctx ~N%`.
const CONTEXT_METER_SEGMENTS: [usize; 2] = [20, 12];

/// Dashboard status line shown above cached values while they are refreshed.
pub(super) const REFRESHING_CONTEXT: &str = "Refreshing context…";

/// Dashboard status line shown above cached cache values while they refresh.
const REFRESHING_CACHE: &str = "Refreshing cache…";

pub(super) struct ContextSample {
    pub(super) projected: Option<u64>,
    pub(super) window: Option<u64>,
    /// The estimate, measured sample and composition shown by the dashboard
    /// as labelled rows.
    pub(super) view: ContextView,
}

/// What a context read can do with the footer's occupancy sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextRead {
    /// The reply is verified for the selected route and may feed the meter.
    Applied,
    /// The reply names a route other than the current selection.
    StaleRoute,
    /// The reply predates a request on the selected route, so its capacity and
    /// pressure may still be the previous route's pair.
    Unverified,
    /// The newest recorded projection is zero and has no nonzero prompt
    /// sample anchoring it. A failed attempt can contribute that zero
    /// (Harness pressure is last-wins), so it must not replace a verified
    /// sample or produce a 0% meter. A surface replacement can also clamp a
    /// zero projection while a nonzero prompt sample remains; that
    /// authoritative zero is applied instead. The dashboard still shows the
    /// rejection with a caveat.
    Zero,
}

/// What a requested `SessionInfo` will be shown as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum InfoFor {
    Session,
    Usage,
    Context {
        seq: u64,
        cache_seq: u64,
        verified: bool,
    },
    ContextMeter {
        seq: u64,
        cache_seq: u64,
        verified: bool,
    },
    Cache {
        seq: u64,
    },
    Reasoning,
    ReasoningCycle,
    /// Rebuilds an open reasoning picker after a route correction.
    ReasoningRefresh,
    Todos,
    Permission,
}

impl InfoFor {
    pub(super) fn command(self) -> &'static str {
        match self {
            Self::Session => "/session",
            Self::Usage => "/usage",
            Self::Context { .. } | Self::ContextMeter { .. } => "/context",
            Self::Cache { .. } => "/cache",
            Self::Reasoning | Self::ReasoningCycle | Self::ReasoningRefresh => "/reasoning",
            Self::Todos => "/todos",
            Self::Permission => "/permission",
        }
    }

    pub(super) fn inspection(self) -> Option<InspectionKind> {
        match self {
            Self::Session => Some(InspectionKind::Session),
            Self::Usage => Some(InspectionKind::Usage),
            Self::Todos => Some(InspectionKind::Todos),
            _ => None,
        }
    }

    pub(super) fn include_model(self) -> bool {
        !matches!(
            self,
            Self::Usage | Self::Todos | Self::ContextMeter { .. } | Self::Cache { .. }
        )
    }
}

impl InspectionKind {
    pub(super) fn purpose(self) -> InfoFor {
        match self {
            Self::Session => InfoFor::Session,
            Self::Usage => InfoFor::Usage,
            Self::Todos => InfoFor::Todos,
        }
    }
}

struct ContextFields {
    estimate: String,
    summary_estimate: String,
    measured: Option<String>,
    model_window: Option<String>,
    composition: Option<String>,
}

fn context_fields(info: &SessionInfo) -> ContextFields {
    let (estimate, summary_estimate) = match (info.projected, info.measured, info.context_window) {
        (Some(used), _, Some(window)) if window > 0 => {
            let value = format!(
                "{} {} of {} ({}%) · recent request capacity",
                meter(used, window, 20),
                tokens::context(used),
                tokens::context(window),
                u128::from(used) * 100 / u128::from(window),
            );
            (value.clone(), format!("estimate {value}"))
        }
        (Some(used), _, _) => {
            let value = format!("{} tokens (recorded window unknown)", tokens::context(used));
            (value.clone(), format!("estimate {value}"))
        }
        (None, Some(measured), _) => (
            "unavailable".into(),
            format!(
                "estimate unavailable · last measured prompt: {} tokens",
                tokens::context(measured)
            ),
        ),
        (None, None, _) => (
            "unavailable (no measured prompt)".into(),
            "estimate unavailable (no measured prompt)".into(),
        ),
    };
    let measured = info
        .measured
        .map(|measured| format!("{} tokens", tokens::context(measured)));
    let model_window = info
        .model_window
        .filter(|window| Some(*window) != info.context_window)
        .map(tokens::context);
    let composition = match (info.system_tokens, info.tools_tokens, info.message_tokens) {
        (Some(system), Some(tools), Some(messages)) => Some(format!(
            "system {} • tools {} • messages {}",
            tokens::context(system),
            tokens::context(tools),
            tokens::context(messages)
        )),
        _ => None,
    };
    ContextFields {
        estimate,
        summary_estimate,
        measured,
        model_window,
        composition,
    }
}

pub(super) fn context_summary(info: &SessionInfo) -> String {
    let fields = context_fields(info);
    let mut text = fields.summary_estimate;
    if let Some(window) = fields.model_window {
        text.push_str(&format!(" · selected model window {window}"));
    }
    text
}

/// The dashboard's content as labelled rows: the headline estimate in the
/// accent tone, then the measured sample, selected-model window and
/// approximate composition as labelled rows. Both this and
/// [`context_summary`] consume [`context_fields`], so wording cannot drift.
pub(super) fn context_view(info: &SessionInfo) -> ContextView {
    let fields = context_fields(info);
    let mut view = ContextView::headline("Estimate", fields.estimate);
    if let Some(measured) = fields.measured {
        view = view.push(ContextRow::labeled("Last measured prompt", measured));
    }
    if let Some(window) = fields.model_window {
        view = view.push(ContextRow::labeled("Selected model window", window));
    }
    if let Some(composition) = fields.composition {
        view = view.push(ContextRow::labeled("Approximate composition", composition));
    }
    view
}

fn cache_activity(usage: &SessionUsage) -> bool {
    usage.cache_read > 0 || usage.cache_write > 0
}

/// Cache reads as a share of prompt input: one decimal below 100%, exact
/// `100%` only on a full hit. Rounding never produces `100.0%` for a miss.
pub(super) fn cache_rate(usage: &SessionUsage) -> Option<String> {
    if !cache_activity(usage) {
        return None;
    }
    let total = usage.input();
    if total == 0 {
        return None;
    }
    if usage.cache_read >= total {
        return Some("100%".into());
    }
    let tenths = (u128::from(usage.cache_read) * 1000 + u128::from(total) / 2) / u128::from(total);
    let tenths = tenths.min(999);
    Some(format!("{}.{}%", tenths / 10, tenths % 10))
}

pub(super) fn cache_usage_unavailable() -> ContextView {
    ContextView::row(
        "Cache",
        "unavailable · token usage is not exposed for this session",
    )
}

/// The cache dashboard's labelled rows and cumulative-usage caveats.
pub(super) fn cache_view(usage: &SessionUsage) -> ContextView {
    let total = usage.input();
    let rate = cache_rate(usage);
    let headline = match &rate {
        Some(rate) => rate.clone(),
        None if total == 0 => "unavailable".into(),
        None => "no cache activity reported".into(),
    };
    let mut view = ContextView::headline("Cache hit rate", headline)
        .push(ContextRow::labeled(
            "Cache reads",
            format!("{} tokens", tokens::context(usage.cache_read)),
        ))
        .push(ContextRow::labeled(
            "Cache writes",
            format!("{} tokens", tokens::context(usage.cache_write)),
        ))
        .push(ContextRow::labeled(
            "Uncached input",
            format!("{} tokens", tokens::context(usage.uncached_input)),
        ));
    if total == 0 {
        view.note("No prompt token usage has been recorded for this session yet.");
    } else if rate.is_none() {
        view.note("This provider or profile has not reported prompt-cache activity.");
    }
    view.note(
        "Cumulative provider-reported usage for this session, including retry attempts and \
         any earlier model selection.",
    );
    view.note(
        "Rate = cache reads ÷ (uncached input + cache reads + cache writes); \
         not context occupancy or cache warmth.",
    );
    view
}

/// `━━━───────` for `used` of `total`.
pub(super) fn meter(used: u64, total: u64, width: usize) -> String {
    let filled = if total == 0 {
        0
    } else {
        ((used as f64 / total as f64) * width as f64).ceil() as usize
    }
    .min(width);
    format!("{}{}", "━".repeat(filled), "─".repeat(width - filled))
}

impl App {
    pub(super) fn ask_info(&mut self, purpose: InfoFor) -> Option<Effect> {
        self.info_request += 1;
        let request_id = self.info_request;
        self.info_for.insert(request_id, purpose);
        Some(Effect::Control(Control::SessionInfo {
            request_id,
            include_model: purpose.include_model(),
        }))
    }

    /// Open a docked read-only inspection panel. Bridge-backed reads start in
    /// a loading state and update the same panel when correlated by request
    /// id; the no-bridge `/todos` path shows the latest observed snapshot.
    pub(super) fn open_inspection(&mut self, kind: InspectionKind) -> Option<Effect> {
        if matches!(self.modal, Some(Modal::Inspection(_))) {
            self.modal = None;
        }
        // Any outstanding inspection read belongs to the previous panel.
        self.info_for
            .retain(|_, purpose| purpose.inspection().is_none());
        self.composer_selection.invalidate();
        self.chrome_selection.cancel();
        if self.viewing() {
            self.inspect_agent(kind);
            self.voice_sync_focus();
            return None;
        }
        if kind == InspectionKind::Todos && !self.bridge {
            self.modal = Some(Modal::Inspection(Inspection::observed_todos(
                self.observed_todos.clone(),
            )));
            self.voice_sync_focus();
            return None;
        }
        let purpose = kind.purpose();
        self.info_request += 1;
        let request_id = self.info_request;
        self.info_for.insert(request_id, purpose);
        self.modal = Some(Modal::Inspection(Inspection::loading(kind, request_id)));
        self.voice_sync_focus();
        Some(Effect::Control(Control::SessionInfo {
            request_id,
            include_model: purpose.include_model(),
        }))
    }

    /// Keep one current-session context projection. A reply for another
    /// model route is stale, and a reply that predates a request on the
    /// selected route still carries the previous route's capacity and
    /// pressure: neither may become the footer's occupancy.
    fn update_context_sample(
        &mut self,
        info: &SessionInfo,
        requested_verified: bool,
        view: &ContextView,
    ) -> ContextRead {
        if info
            .route
            .as_deref()
            .is_some_and(|route| route != self.info.model)
        {
            return ContextRead::StaleRoute;
        }
        // A read started before verification may return a projection captured
        // before the verifying turn; only a read started while verified can
        // prove the pair it returns.
        if !requested_verified || !self.context_verified {
            return ContextRead::Unverified;
        }
        // A zero projection is usable only when a nonzero prompt sample
        // still anchors it: a compaction or other surface replacement can
        // legitimately clamp the estimate to zero. A failed attempt leaves a
        // zero prompt sample, so it must not replace verified occupancy or
        // produce a 0% meter. An absent sample is not evidence either.
        if info.projected == Some(0) && info.measured.is_none_or(|measured| measured == 0) {
            return ContextRead::Zero;
        }
        self.context = Some(ContextSample {
            projected: info.projected,
            window: info.context_window.filter(|window| *window > 0),
            view: view.clone(),
        });
        ContextRead::Applied
    }

    pub(super) fn next_context_seq(&mut self) -> u64 {
        self.context_seq = self.context_seq.wrapping_add(1);
        self.context_seq
    }

    fn context_read_pending(&self) -> bool {
        self.info_for.values().any(|purpose| {
            matches!(
                purpose,
                InfoFor::Context { .. } | InfoFor::ContextMeter { .. }
            )
        })
    }

    fn context_refresh_allowed(&self) -> bool {
        self.context_meter
            && self.context_verified
            && self.session_live
            && !self.replaying
            && self.bridge
            && self.connection == Connection::Ready
    }

    /// Ask for a background projection read when enabled. A state change that
    /// arrives while a read is in flight is remembered for that read's finish.
    pub(super) fn request_context_refresh(&mut self) -> Option<Effect> {
        if !self.context_refresh_allowed() {
            return None;
        }
        if self.context_read_pending() {
            self.context_refresh_after = true;
            return None;
        }
        self.context_refresh_after = false;
        let seq = self.next_context_seq();
        let cache_seq = self.next_cache_seq();
        self.ask_info(InfoFor::ContextMeter {
            seq,
            cache_seq,
            verified: self.context_verified,
        })
    }

    pub(super) fn refresh_context(&mut self) {
        if let Some(effect) = self.request_context_refresh() {
            self.effects.push(effect);
        }
    }

    fn after_context_read(&mut self) {
        if self.context_refresh_after {
            self.context_refresh_after = false;
            self.refresh_context();
        }
    }

    pub(super) fn next_cache_seq(&mut self) -> u64 {
        self.cache_seq = self.cache_seq.wrapping_add(1);
        self.cache_seq
    }

    fn cache_active(&self) -> bool {
        self.cache_meter || self.modal.as_ref().is_some_and(Modal::is_main_cache)
    }

    fn cache_read_pending(&self) -> bool {
        self.info_for
            .values()
            .any(|purpose| matches!(purpose, InfoFor::Cache { .. }))
    }

    /// Ask for the cumulative cache projection when needed. `force` is used
    /// by the open dashboard, which reads even with the footer rate off and
    /// before a live turn has marked the session attached.
    pub(super) fn request_cache_refresh(&mut self, force: bool) -> Option<Effect> {
        if !force && (!self.cache_active() || !self.session_live) {
            return None;
        }
        if (self.replaying && !force) || !self.bridge || self.connection != Connection::Ready {
            return None;
        }
        if self.cache_read_pending() {
            self.cache_refresh_after = true;
            return None;
        }
        self.cache_refresh_after = false;
        let seq = self.next_cache_seq();
        self.ask_info(InfoFor::Cache { seq })
    }

    pub(super) fn refresh_cache(&mut self) {
        if let Some(effect) = self.request_cache_refresh(false) {
            self.effects.push(effect);
        }
    }

    /// Refresh the shared projection read when context can make it, otherwise
    /// start a cache-only read. A context reply carries the same cumulative
    /// `tokenUsage`, so it updates the cache sample under its cache generation.
    pub(super) fn refresh_context_and_cache(&mut self) {
        if !self.context_refresh_allowed() {
            if let Some(effect) = self.request_cache_refresh(false) {
                self.effects.push(effect);
            }
        } else if let Some(effect) = self.request_context_refresh() {
            self.effects.push(effect);
        }
        // When an allowed context read was already in flight,
        // `request_context_refresh` queued its follow-up and that reply carries
        // the same cumulative projection. Starting a cache-only read here
        // would supersede it and duplicate the request.
    }

    fn after_cache_read(&mut self) {
        if self.cache_refresh_after {
            self.cache_refresh_after = false;
            self.refresh_cache();
        }
    }

    fn apply_cache_usage(&mut self, usage: Option<SessionUsage>, seq: u64) {
        if seq != self.cache_seq {
            return;
        }
        self.cache = usage;
        if let Some(view) = self.modal.as_mut().and_then(Modal::main_cache) {
            *view = match usage {
                Some(usage) => cache_view(&usage),
                None => cache_usage_unavailable(),
            };
        }
        self.after_cache_read();
    }

    fn cache_read_failed(&mut self, error: &str) {
        let cached = self.cache;
        if let Some(view) = self.modal.as_mut().and_then(Modal::main_cache) {
            *view = match cached {
                Some(usage) => {
                    let mut updated = cache_view(&usage);
                    updated.note(format!(
                        "Refresh failed · {} · showing the last sample.",
                        safe_text(error)
                    ));
                    updated
                }
                None => ContextView::row("Cache", format!("unavailable · {}", safe_text(error))),
            };
        }
        self.after_cache_read();
    }

    pub(super) fn clear_cache(&mut self) {
        self.cache = None;
        self.cache_refresh_after = false;
        self.cache_seq = self.cache_seq.wrapping_add(1);
    }

    /// The footer's compact cache hit rate, when enabled and supported by
    /// reported cache activity.
    pub fn cache_footer(&self) -> Option<String> {
        if !self.cache_meter {
            return None;
        }
        let usage = match self.agent_view() {
            Some(view) => view.facts().usage()?,
            None => self.cache?,
        };
        let usage = &usage;
        Some(format!("CH{}", cache_rate(usage)?))
    }

    #[cfg(test)]
    pub fn set_cache_sample(&mut self, usage: Option<SessionUsage>) {
        self.cache = usage;
    }

    #[cfg(test)]
    pub fn set_cache_meter(&mut self, enabled: bool) {
        self.cache_meter = enabled;
    }

    /// Footer occupancy forms, widest first. The footer shows the widest one
    /// that fits its remaining budget, or none before it crowds the status row.
    pub fn context_footer_forms(&self, width: usize) -> Vec<String> {
        self.context_footer_sample(width)
            .map(|(used, window)| {
                let percent = u128::from(used) * 100 / u128::from(window);
                let mut forms = Vec::new();
                if width >= CONTEXT_FULL_WIDTH {
                    let label = format!(
                        "{} of {} ({percent}%)",
                        tokens::context(used),
                        tokens::context(window)
                    );
                    // Two blank cells keep the last glyph's ink off the first digit.
                    for segments in CONTEXT_METER_SEGMENTS {
                        forms.push(format!("{}  {label}", meter(used, window, segments)));
                    }
                }
                forms.push(format!("ctx ~{percent}%"));
                forms
            })
            .unwrap_or_default()
    }

    fn context_footer_sample(&self, width: usize) -> Option<(u64, u64)> {
        if !self.context_meter || width < CONTEXT_COMPACT_WIDTH {
            return None;
        }
        if let Some(view) = self.agent_view() {
            return view.facts().occupancy();
        }
        let sample = self.context.as_ref()?;
        let used = sample.projected?;
        let window = sample.window.filter(|window| *window > 0)?;
        Some((used, window))
    }

    /// The widest occupancy form offered at `width`, before footer fitting.
    #[cfg(test)]
    pub fn context_footer(&self, width: usize) -> Option<String> {
        self.context_footer_forms(width).into_iter().next()
    }

    pub(super) fn open_context_picker(&mut self) {
        let badge = if self.context_meter {
            ("On".into(), Tone::Info)
        } else {
            ("Off".into(), Tone::Info)
        };
        let items = vec![
            Item {
                search: String::new(),
                label: "Toggle meter".into(),
                badge: Some(badge),
                detail: "Show occupancy on the right of the footer".into(),
                value: "toggle".into(),
            },
            Item {
                search: String::new(),
                label: "Dashboard".into(),
                badge: None,
                detail: "Estimate, composition and capacity caveats".into(),
                value: "dashboard".into(),
            },
        ];
        self.open_picker(
            PickerKind::Context,
            Picker::new("Context", "enter choose · esc close", "")
                .with_items(items)
                .docked(),
        );
    }

    pub(super) fn open_context_dashboard(&mut self) -> Option<Effect> {
        if self.viewing() {
            self.open_agent_context();
            return None;
        }
        let connected = self.bridge && self.connection == Connection::Ready;
        let cached = self.context.is_some();
        let mut view = match &self.context {
            Some(sample) => sample.view.clone(),
            None if connected => ContextView::row("Context", "Reading context from Harness…"),
            None => ContextView::row("Context", "unavailable · Harness bridge is not connected."),
        };
        if !connected && cached {
            view.note("Harness bridge disconnected · showing the last sample.");
        } else if connected && cached {
            view.note_first_once(REFRESHING_CONTEXT);
        }
        self.modal = Some(Modal::Context {
            agent_request_id: None,
            view,
            scroll: 0,
            page: 1,
        });
        if !connected {
            return None;
        }
        self.context_refresh_after = false;
        let seq = self.next_context_seq();
        let cache_seq = self.next_cache_seq();
        self.ask_info(InfoFor::Context {
            seq,
            cache_seq,
            verified: self.context_verified,
        })
    }

    pub(super) fn open_cache_picker(&mut self) {
        let badge = if self.cache_meter {
            ("On".into(), Tone::Info)
        } else {
            ("Off".into(), Tone::Info)
        };
        let items = vec![
            Item {
                search: String::new(),
                label: "Toggle CH".into(),
                badge: Some(badge),
                detail: "Show cache hit rate between directory and tokens".into(),
                value: "toggle".into(),
            },
            Item {
                search: String::new(),
                label: "Dashboard".into(),
                badge: None,
                detail: "Cached reads, writes, uncached input and caveats".into(),
                value: "dashboard".into(),
            },
        ];
        self.open_picker(
            PickerKind::Cache,
            Picker::new("Cache", "enter choose · esc close", "")
                .with_items(items)
                .docked(),
        );
    }

    pub(super) fn open_cache_dashboard(&mut self) -> Option<Effect> {
        if self.viewing() {
            self.open_agent_cache();
            return None;
        }
        let connected = self.bridge && self.connection == Connection::Ready;
        let cached = self.cache;
        let mut view = match cached {
            Some(usage) => cache_view(&usage),
            None if connected => ContextView::row("Cache", "Reading cache usage from Harness…"),
            None => ContextView::row("Cache", "unavailable · Harness bridge is not connected."),
        };
        if !connected && cached.is_some() {
            view.note("Harness bridge disconnected · showing the last sample.");
        } else if connected && cached.is_some() {
            view.note_first_once(REFRESHING_CACHE);
        }
        self.modal = Some(Modal::Cache {
            agent_request_id: None,
            view,
            scroll: 0,
            page: 1,
        });
        if !connected {
            return None;
        }
        self.cache_refresh_after = false;
        self.request_cache_refresh(true)
    }

    /// Shows `/session`, `/usage`, `/context`, `/cache`, `/todos` or the
    /// `/reasoning` picker.
    pub(super) fn session_info(
        &mut self,
        request_id: u64,
        result: Result<Box<SessionInfo>, String>,
    ) {
        let Some(purpose) = self.info_for.remove(&request_id) else {
            return;
        };
        if purpose == InfoFor::Permission {
            let (current, error) = match result {
                Ok(info) => (info.permission, None),
                Err(error) => (None, Some(error)),
            };
            self.permission = current.as_deref().map(safe_text).unwrap_or_default();
            let confirming = self.permission_change == Some(PermissionChange::Confirming);
            if confirming {
                self.permission_change = None;
            }
            let announce = std::mem::take(&mut self.permission_announce);
            let failed = std::mem::take(&mut self.permission_failure);
            if confirming && self.permission.is_empty() {
                self.notify(
                    match error {
                        Some(error) => format!(
                            "Permission status unavailable: {} · use /permissions",
                            safe_text(&error)
                        ),
                        None => "Effective permissions not verified · use /permissions".into(),
                    },
                    Tone::Warning,
                );
            } else if confirming && failed {
                self.notify(
                    format!("Permissions: {} · change not confirmed", self.permission),
                    Tone::Warning,
                );
            } else if confirming && announce {
                self.notify(format!("Permissions: {}", self.permission), Tone::Info);
            }
            return;
        }
        if let Some(kind) = purpose.inspection() {
            let session = self.info.session.clone();
            self.finish_inspection(request_id, kind, &session, result);
            return;
        }
        let info = match result {
            Ok(info) => info,
            Err(error) => {
                let cache_read = match purpose {
                    InfoFor::ContextMeter { cache_seq, .. }
                    | InfoFor::Context { cache_seq, .. } => Some(cache_seq),
                    InfoFor::Cache { seq } => Some(seq),
                    _ => None,
                };
                match purpose {
                    InfoFor::ContextMeter { seq, .. } if seq == self.context_seq => {
                        self.context = None;
                        self.after_context_read();
                    }
                    InfoFor::Context { seq, .. } if seq == self.context_seq => {
                        self.context = None;
                        if let Some(view) = self.modal.as_mut().and_then(Modal::main_context) {
                            *view = ContextView::row(
                                "Context",
                                format!("unavailable · {}", safe_text(&error)),
                            );
                        }
                        self.after_context_read();
                    }
                    InfoFor::Context { .. }
                    | InfoFor::ContextMeter { .. }
                    | InfoFor::Cache { .. }
                    | InfoFor::ReasoningRefresh => {}
                    _ => {
                        self.push(Cell::Error(safe_text(&format!(
                            "{}: {error}",
                            purpose.command()
                        ))));
                        self.viewport.follow_tail();
                    }
                }
                // A failed read that owned the newest cache generation must
                // resolve an open cache dashboard and release any queued
                // refresh, even when it was issued as a context read. If the
                // context failure above started a newer read, that read now
                // owns the generation and will settle the dashboard itself.
                if cache_read == Some(self.cache_seq) {
                    self.cache_read_failed(&error);
                }
                return;
            }
        };
        if let InfoFor::ContextMeter { cache_seq, .. } | InfoFor::Context { cache_seq, .. } =
            purpose
        {
            self.apply_cache_usage(info.usage, cache_seq);
        }
        match purpose {
            InfoFor::Permission => unreachable!("handled above"),
            InfoFor::Todos | InfoFor::Usage | InfoFor::Session => {
                unreachable!("inspection purposes handled above")
            }
            InfoFor::ReasoningRefresh => {
                // A background refresh after a route correction: update the
                // reasoning picker in place if it is still open and the read
                // is for the route now shown; never open or report anything.
                if info.route.as_deref() == Some(self.info.model.as_str())
                    && !info.efforts.is_empty()
                {
                    let current = self.effort.clone().unwrap_or_else(|| "default".into());
                    if let Some(Modal::Picker {
                        picker,
                        kind: PickerKind::Efforts,
                    }) = &mut self.modal
                    {
                        picker.set_items(effort_items(&info, &current));
                        self.efforts_default = info.default_effort.clone();
                    }
                }
            }
            InfoFor::Reasoning => {
                if self.reasoning_levels(&info).is_none() {
                    return;
                }
                let current = self.effort.clone().unwrap_or_else(|| "default".into());
                let items = effort_items(&info, &current);
                let mut picker = Picker::new(
                    "Reasoning effort",
                    "enter apply to the next steps · esc close",
                    "",
                )
                .with_items(items)
                .docked();
                picker.select_value(&current);
                self.open_picker(PickerKind::Efforts, picker);
                self.efforts_default = info.default_effort.clone();
            }
            InfoFor::ReasoningCycle => {
                if self.model_change != ModelChange::Stable {
                    // A newer model operation owns the validated path now.
                    return;
                }
                if info
                    .route
                    .as_deref()
                    .is_some_and(|route| route != self.info.model)
                {
                    self.notify(
                        "Model changed while reading reasoning · Shift+Tab again",
                        Tone::Warning,
                    );
                    return;
                }
                let Some(levels) = self.reasoning_levels(&info) else {
                    return;
                };
                // A resumed session can know its current effort before this
                // frontend has seen a model/selection event.
                let current = self.effort.as_deref().or(info.effort.as_deref());
                let Some(next) = next_effort(current, &levels) else {
                    return;
                };
                if current == Some(next.as_str()) {
                    self.notify(
                        format!("Only one reasoning level is available: {next}"),
                        Tone::Info,
                    );
                    return;
                }
                let route = self.info.model.clone();
                if let Some(effect) = self.set_effort(&next) {
                    self.reasoning_cycle = Some(ReasoningCycle {
                        route,
                        effort: next,
                        confirm_by: None,
                    });
                    self.effects.push(effect);
                }
            }
            InfoFor::ContextMeter { seq, verified, .. } => {
                if seq == self.context_seq {
                    let view = context_view(&info);
                    match self.update_context_sample(&info, verified, &view) {
                        ContextRead::Applied => {}
                        ContextRead::Zero => {
                            // No usable sample remains. Re-arm the route so the
                            // next live turn's prompt usage can verify it, and
                            // keep settlement gated away from the zero.
                            if self.context.is_none() {
                                self.context_verified = false;
                            }
                        }
                        ContextRead::StaleRoute | ContextRead::Unverified => {
                            self.context = None;
                        }
                    }
                    self.after_context_read();
                }
            }
            InfoFor::Context { seq, verified, .. } => {
                if seq == self.context_seq {
                    let mut view = context_view(&info);
                    match self.update_context_sample(&info, verified, &view) {
                        ContextRead::Applied => {}
                        ContextRead::Unverified => {
                            self.context = None;
                            // The dashboard shows the independent observations
                            // and says they predate the selected route.
                            view.note(
                                "not yet verified for this model selection · \
                                 the recorded capacity and pressure may predate it",
                            );
                        }
                        ContextRead::Zero => {
                            // Keep any footer sample and re-arm the route when
                            // none remains; the raw zero observation stays
                            // visible here.
                            let had_sample = self.context.is_some();
                            if !had_sample {
                                self.context_verified = false;
                            }
                            view.note(if had_sample {
                                "the newest recorded projection is zero with no nonzero prompt sample · \
                                 the footer keeps its last verified sample"
                            } else {
                                "the newest recorded projection is zero with no nonzero prompt sample · \
                                 the footer stays hidden until a fresh sample"
                            });
                        }
                        ContextRead::StaleRoute => {
                            self.context = None;
                            view = ContextView::row(
                                "Context",
                                "changed while reading context · reopen /context",
                            );
                        }
                    }
                    if let Some(open) = self.modal.as_mut().and_then(Modal::main_context) {
                        *open = view;
                    }
                    self.after_context_read();
                }
            }
            InfoFor::Cache { seq } => {
                self.apply_cache_usage(info.usage, seq);
            }
        }
    }

    /// Apply a correlated `SessionInfo` reply to the active inspection panel.
    /// Replies for a closed, replaced or different panel are ignored silently:
    /// they never append to the transcript or reopen the panel.
    pub(super) fn finish_inspection(
        &mut self,
        request_id: u64,
        kind: InspectionKind,
        session: &str,
        result: Result<Box<SessionInfo>, String>,
    ) {
        let Some(Modal::Inspection(panel)) = &mut self.modal else {
            return;
        };
        if panel.kind() != kind || panel.request() != Some(request_id) {
            return;
        }
        panel.clear_request();
        match result {
            Err(error) => panel.set_error(format!("{}: {}", kind.command(), safe_text(&error))),
            Ok(info) => match kind {
                InspectionKind::Todos => match info.todos {
                    Some(todos) if !todos.is_empty() => {
                        panel.set_todos(display_todos(todos), false)
                    }
                    Some(_) => panel.set_empty("Harness todo list is empty.".into()),
                    None => panel.set_unavailable("Harness todo projection unavailable.".into()),
                },
                InspectionKind::Usage => match info.usage {
                    Some(usage) => panel.set_lines(vec![
                        "Usage this session".into(),
                        format!(
                            "input {} (uncached {} • cache read {} • cache write {})",
                            tokens::context(usage.input()),
                            tokens::context(usage.uncached_input),
                            tokens::context(usage.cache_read),
                            tokens::context(usage.cache_write),
                        ),
                        format!("output {}", tokens::context(usage.output)),
                        format!(
                            "total {}",
                            tokens::context(usage.input().saturating_add(usage.output))
                        ),
                    ]),
                    None => panel.set_unavailable("Usage this session: unavailable".into()),
                },
                InspectionKind::Session => {
                    let mut lines = vec![format!(
                        "Session {}",
                        info.title.as_deref().unwrap_or("(untitled)")
                    )];
                    lines.push(format!("id {session}"));
                    if let Some(route) = &info.route {
                        let effort = info
                            .effort
                            .as_deref()
                            .map(|effort| format!(" • reasoning {effort}"))
                            .unwrap_or_default();
                        lines.push(format!("model {route}{effort}"));
                    }
                    if let Some(cwd) = &info.cwd {
                        lines.push(format!(
                            "directory {}",
                            crate::transcript::display_path(std::path::Path::new(cwd))
                        ));
                    }
                    if let Some(permission) = &info.permission {
                        lines.push(format!("permission {permission}"));
                    }
                    lines.push(format!("context {}", context_summary(&info)));
                    lines.push(match info.usage {
                        Some(usage) => format!(
                            "tokens {} in • {} out",
                            tokens::context(usage.input()),
                            tokens::context(usage.output),
                        ),
                        None => "token usage unavailable".into(),
                    });
                    panel.set_lines(lines);
                }
            },
        }
    }

    pub(super) fn usage_reported(
        &mut self,
        input: u64,
        output: u64,
        prompt_tokens: Option<u64>,
        route: Option<&str>,
        now: Instant,
    ) {
        self.usage.0 = self.usage.0.saturating_add(input);
        self.usage.1 = self.usage.1.saturating_add(output);
        self.note_context_turn_activity();
        if self.busy() && !self.replaying {
            self.token_display.retarget(self.usage.1, now);
        } else {
            // Historical replay and late reports are never animated.
            self.token_display.snap(self.usage.1);
        }
        // The first meaningful prompt-side usage sample of a turn that
        // started after a route change proves the new route's request
        // record is current: Harness writes `request/context` before
        // dispatch, so a read now is that route's capacity plus this
        // sample's pressure. An empty or output-only object, replayed
        // usage, a turn started before the change, or another route's
        // sample must not consume `context_turn_started`; a later
        // qualifying sample can still verify the route.
        // Turn identity comes from the transport, not from the flag
        // or route alone: SdkSession drops any session event whose seq
        // is not greater than the last processed one, and the pinned
        // SDK writes one ordered stream per session. A source that
        // could deliver a stale turn's usage with a new seq would
        // need an explicit turn id here.
        let prompt_reported = prompt_tokens.is_some_and(|tokens| tokens > 0);
        let route_matches = route == Some(self.info.model.as_str());
        let mut context_read_started = false;
        if !self.replaying
            && self.context_turn_started
            && !self.context_verified
            && prompt_reported
            && route_matches
        {
            self.context_verified = true;
            // Eligibility is not consumed: if this read comes back
            // with a zero projection the route is re-armed, and a
            // later sample (or normal completion with activity)
            // in the same turn must still be able to verify. The
            // `!context_verified` gate above keeps a verified turn
            // from issuing further reads.
            if let Some(effect) = self.request_context_refresh() {
                self.effects.push(effect);
                context_read_started = true;
            }
        }
        // Cache totals are cumulative and independent of route
        // verification. A verification read above carries the same
        // cumulative usage projection and updates the cache sample;
        // otherwise each reported response refreshes the cache in
        // real time.
        if !self.replaying && prompt_reported && !context_read_started {
            self.refresh_cache();
        }
    }

    /// Record that the unverified route's live turn produced assistant
    /// activity (evidence it spent a model call on the selected route).
    pub(super) fn note_context_turn_activity(&mut self) {
        if !self.replaying && self.context_turn_started {
            self.context_turn_saw_activity = true;
        }
    }
}
