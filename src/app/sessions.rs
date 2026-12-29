//! The session picker, switching between sessions and per-session composer stashes.

use super::{
    App, CWD_UNCONFIRMED, Connection, Effect, SkillMenu, Tone, plugin_commands::Submitted,
};
use crate::{
    attachments::Image,
    composer::Composer,
    display::safe_text,
    interaction::Interaction,
    modal::{Modal, PickerKind, SessionChildPicker, SessionsModal},
    picker::{Choice, Item, Picker},
    review_ui::Review,
    transcript::Cell,
    transport::{
        Control, DELEGATED_SESSION_LIMIT, ModelChange, SESSION_ROOT_LIMIT, SessionCatalog,
        SessionEntry, SessionTitle,
    },
    voice,
    whale::Whale,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

pub(super) const SESSION_PICKER_HINT: &str = "Enter switch · Ctrl+S subagents · Esc close";

pub(super) const SESSION_REFRESH_HINT: &str = "Refreshing sessions… · ↓ to choose · Esc close";

pub(super) const SESSION_REFRESH_WAIT_HINT: &str = "Refreshing sessions… · Esc close";

/// Quiet time after the last input or applied update before a background
/// `/sessions` listing may start.
pub(super) const SESSIONS_PREFETCH_IDLE: Duration = Duration::from_secs(1);

const SESSION_CHILD_HINT: &str = "Enter opens root · Ctrl+S roots · Esc back";

const SESSION_FILTER_HINT: &str = "Filter list · /sessions <query> searches content";

const SESSION_CHILD_FILTER_HINT: &str = "Filter subagents…";

/// Sessions show a title and a compact metadata line, so the picker can use
/// more of a wide terminal than single-line pickers.
const SESSION_PICKER_MAX_WIDTH: u16 = 120;

const SESSION_ID_PREVIEW_CHARS: usize = 8;

/// Rows per lazy exact-title request. A filter over the whole list hydrates
/// in successive batches so one slow log cannot hold every title back.
const SESSION_TITLE_BATCH: usize = 20;

/// One session's unsent composer state, retained in memory only.
///
/// Ownership moves, never copies: the composer struct and the staged
/// `Vec<Image>` change hands whole. Inline image payloads stay shared
/// behind `ImageData`'s `Arc` backing and keep their charge against the
/// existing global `ImageBudget`, so retaining stashes cannot exceed the
/// encoded-byte bound that already governs live staging; `/attach` file
/// references are durable Harness-store pointers and carry no payload.
/// Draft *text* retention is bounded in aggregate by `Composer::LIMIT`
/// (one maximal draft) across all stashes — see `stash_insert`.
pub(super) struct SessionStash {
    pub(super) composer: Composer,
    pub(super) staged: Vec<Image>,
    pub(super) staged_ids: Vec<u64>,
}

/// How the latest `/sessions` catalog read stands. Only `Ready` is a complete
/// successful listing and may invalidate a selection.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum SessionsFeed {
    #[default]
    Idle,
    /// A request was sent while opening the picker.
    Loading,
    /// A complete successful listing.
    Ready,
    /// The latest refresh failed; cached rows remain if any.
    Failed(String),
    /// The Harness bridge is unavailable.
    Unavailable,
}

/// One-shot background `/sessions` listing state. Once attempted it stays
/// `Done` for this process so a failed background read never repeats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SessionsPrefetch {
    #[default]
    Idle,
    Scheduled(Instant),
    Done,
}

/// Enforce the presentation caps independently of the transport, preserving
/// creation order so a refresh cannot expand the displayed window past
/// Harness's bounded answer.
pub(super) fn bound_session_catalog(catalog: SessionCatalog) -> SessionCatalog {
    let mut roots = 0;
    let mut delegated = 0;
    let entries = catalog
        .entries
        .into_iter()
        .filter(|entry| {
            if entry.delegated {
                if delegated >= DELEGATED_SESSION_LIMIT {
                    return false;
                }
                delegated += 1;
            } else {
                if roots >= SESSION_ROOT_LIMIT {
                    return false;
                }
                roots += 1;
            }
            true
        })
        .collect();
    SessionCatalog {
        entries,
        root_total: catalog.root_total.max(roots),
        delegated_total: catalog.delegated_total.max(delegated),
    }
}

/// A refreshed row without a title keeps the cached title it had, and whether
/// that title was read since the picker opened. An explicit failure from the
/// new listing wins over a cached title.
fn carry_cached_title(old: &SessionEntry, entry: &mut SessionEntry) {
    if entry.title.is_none() && !entry.title_unavailable {
        entry.title.clone_from(&old.title);
        entry.title_unavailable = old.title_unavailable;
        entry.title_loaded = old.title_loaded;
    }
}

/// Replace a complete listing while preserving titles already cached by row
/// identity. Membership, order and totals stay the new listing's authority.
fn merge_ready_catalog(previous: &SessionCatalog, mut catalog: SessionCatalog) -> SessionCatalog {
    for entry in &mut catalog.entries {
        if let Some(old) = previous.entries.iter().find(|old| old.id == entry.id) {
            carry_cached_title(old, entry);
        }
    }
    bound_session_catalog(catalog)
}

pub(super) fn ago(created_ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    let seconds = now.saturating_sub(created_ms) / 1000;
    match seconds {
        0..60 => "just now".into(),
        60..3_600 => format!("{}m ago", seconds / 60),
        3_600..86_400 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

impl App {
    /// Move the live composer state out, leaving an empty composer.
    pub(super) fn take_live_stash(&mut self) -> SessionStash {
        SessionStash {
            composer: std::mem::take(&mut self.draft),
            staged: std::mem::take(&mut self.staged),
            staged_ids: std::mem::take(&mut self.staged_ids),
        }
    }

    pub(super) fn restore_stash(&mut self, stash: SessionStash) {
        self.draft = stash.composer;
        self.staged = stash.staged;
        self.staged_ids = stash.staged_ids;
    }

    /// Insert a stash under `id`, keeping total stashed draft text
    /// within `Composer::LIMIT` (the bound the composer itself enforces
    /// on one draft) by evicting oldest-first. Inline image payloads
    /// need no separate bound: their `Charge`s already draw on the one
    /// global `ImageBudget`. Returns evicted session IDs that held
    /// content, so the caller can tell the user — eviction is never
    /// silent.
    fn stash_insert(&mut self, id: String, stash: SessionStash) -> Vec<String> {
        self.draft_stash.retain(|(existing, _)| *existing != id);
        let mut total: usize = self
            .draft_stash
            .iter()
            .map(|(_, held)| held.composer.text().len())
            .sum();
        let incoming = stash.composer.text().len();
        let mut evicted = Vec::new();
        while total + incoming > crate::composer::LIMIT && !self.draft_stash.is_empty() {
            let (gone_id, gone) = self.draft_stash.remove(0);
            total -= gone.composer.text().len();
            if !gone.composer.text().is_empty() || !gone.staged.is_empty() {
                evicted.push(gone_id);
            }
        }
        self.draft_stash.push((id, stash));
        evicted
    }

    fn stash_take(&mut self, id: &str) -> Option<SessionStash> {
        let pos = self.draft_stash.iter().position(|(held, _)| held == id)?;
        Some(self.draft_stash.remove(pos).1)
    }

    fn note_stash_evictions(&mut self, evicted: Vec<String>) {
        if !evicted.is_empty() {
            let message = format!(
                "Discarded saved draft for {} (memory limit)",
                evicted.join(", ")
            );
            self.notify(message.clone(), Tone::Warning);
            // A toast alone would be wiped by the resumed session's
            // transcript reset; leave a durable line as well.
            self.push(Cell::Notice(safe_text(&message)));
        }
    }

    /// Begin a switch at dispatch time: park the outgoing session's
    /// composer state, then restore `target`'s stash when reopening an
    /// existing session (`Some`). `/new` passes `None`: the fresh session
    /// starts empty and its ID is only known at attach, so the target slot
    /// stays empty until commit. Edits made while reopening therefore
    /// belong to the target from the start. No-ops for the current session,
    /// before any session is attached (startup/unattached typing becomes
    /// the target's at commit), and while a switch is already in flight
    /// (conflict retry re-dispatches the same switch).
    pub(super) fn begin_switch_to(&mut self, target: Option<&str>) {
        self.close_agent_view(Instant::now());
        self.find = None;
        let from = self.info.session.clone();
        if from.is_empty() || target == Some(from.as_str()) || self.switch_stash.is_some() {
            return;
        }
        self.leave_pasting();
        self.settle_draft();
        self.restore_prompts();
        let outgoing = self.take_live_stash();
        let evicted = self.stash_insert(from.clone(), outgoing);
        if let Some(stash) = target.and_then(|target| self.stash_take(target)) {
            self.restore_stash(stash);
        }
        self.switch_stash = Some((from, target.unwrap_or_default().to_owned()));
        self.note_stash_evictions(evicted);
    }

    /// Undo an uncommitted switch: park the target-bound live state
    /// under the target (text typed while reopening is retained there,
    /// visible again on a successful entry) and restore the outgoing
    /// session's draft untouched.
    pub(super) fn rollback_switch(&mut self) {
        let Some((from, to)) = self.switch_stash.take() else {
            return;
        };
        self.leave_pasting();
        self.settle_draft();
        let from_stash = self.stash_take(&from);
        if !to.is_empty() {
            let live = self.take_live_stash();
            let evicted = self.stash_insert(to, live);
            self.note_stash_evictions(evicted);
        }
        if let Some(stash) = from_stash {
            self.restore_stash(stash);
        }
    }

    /// Attach committed the switch: the outgoing stash stays parked
    /// under its session and the live composer is the target's.
    fn commit_switch(&mut self) {
        self.switch_stash = None;
    }

    /// Put a rolled-back switch's initiating modal back and reconcile it
    /// against the catalog, if Harness returned while the dialog was hidden.
    fn restore_initiating_view(&mut self) {
        let previous = self.pending_session_view.take();
        if self.modal.is_none() {
            self.modal = previous;
        }
        self.reconcile_restored_sessions();
    }

    /// Shared rollback for a failed resume: put the outgoing composer and
    /// initiating view back and set the connection state it implies.
    pub(super) fn restore_failed_switch(&mut self, connection: Connection) {
        self.rollback_switch();
        self.connection = connection;
        self.sync_activity_clock();
        self.restore_initiating_view();
    }

    /// Report a failed action in the footer and durably in the transcript.
    pub(super) fn notify_failure(&mut self, reason: &str) {
        self.notify(reason, Tone::Error);
        self.push(Cell::Error(safe_text(reason)));
    }

    /// Undo a transition that never reached the transport: restore the
    /// outgoing composer and initiating view, and drop any search-hit
    /// navigation that belonged to the refused attempt. Unrelated generic
    /// errors must not call this while a switch is genuinely in flight.
    pub(super) fn reject_switch(&mut self, reason: &str) {
        self.rollback_switch();
        self.pending_search_navigation = None;
        self.restore_initiating_view();
        self.notify_failure(reason);
        self.viewport.follow_tail();
    }

    pub(super) fn pick_session(&mut self, value: String, seq: Option<u64>) -> Option<Effect> {
        if self.attached_session() == Some(value.as_str()) {
            // A search hit in the current session needs no resume: land
            // on the match in the pager directly.
            if let Some(seq) = seq {
                return self.open_review(Review::older_at_seq(seq));
            }
            self.modal = None;
            self.notify("That is the current session", Tone::Info);
            return None;
        }
        if self.model_change == ModelChange::Pending {
            self.notify(
                "Wait for model validation before switching sessions",
                Tone::Warning,
            );
            return None;
        }
        if self.busy()
            || matches!(
                self.connection,
                Connection::Connecting | Connection::Resuming | Connection::Lost
            )
        {
            self.notify(
                "Wait for Harness to be ready before switching sessions",
                Tone::Warning,
            );
            return None;
        }
        if matches!(self.modal, Some(Modal::Sessions(_) | Modal::Review(_))) {
            self.pending_session_view = self.modal.take();
        } else {
            self.modal = None;
        }
        self.begin_switch_to(Some(&value));
        self.pending_search_navigation = seq.map(|seq| (value.clone(), seq));
        Some(Effect::Resume(value))
    }

    /// Enter on the current root closes the dialog with a no-switch notice and
    /// no RPC; any other root goes through the existing switch path.
    fn pick_root_session(&mut self, root_id: &str) -> Option<Effect> {
        if self.attached_session() == Some(root_id) {
            self.dismiss_modal();
            self.notify("That is the current session", Tone::Info);
            return None;
        }
        self.pick_session(root_id.to_owned(), None)
    }

    /// The session actually attached to this frontend, if any. `info.session`
    /// can also hold a failed startup target while Unattached; that is not a
    /// current session.
    fn attached_session(&self) -> Option<&str> {
        (self.session_attached
            && matches!(self.connection, Connection::Ready | Connection::Resuming))
        .then_some(self.info.session.as_str())
    }

    /// A row with no title to show or filter by until it is read.
    fn awaits_title(session: &SessionEntry) -> bool {
        session.title.is_none() && !session.title_loaded
    }

    fn session_label(session: &SessionEntry) -> String {
        if let Some(title) = &session.title {
            title.clone()
        } else if session.title_unavailable {
            "(title unavailable)".into()
        } else if Self::awaits_title(session) {
            "(loading title)".into()
        } else {
            "(untitled)".into()
        }
    }

    fn short_session_id(id: &str) -> &str {
        match id.char_indices().nth(SESSION_ID_PREVIEW_CHARS) {
            Some((end, _)) => &id[..end],
            None => id,
        }
    }

    fn session_project(cwd: &str) -> Option<&str> {
        std::path::Path::new(cwd)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
    }

    /// The compact row summary and the hidden text that still filters by full
    /// path and ID. `extra_search` carries parent context for child rows.
    fn session_metadata(session: &SessionEntry, extra_search: &str) -> (String, String) {
        let mut shown = vec![ago(session.opened_ms)];
        if let Some(project) = session.cwd.as_deref().and_then(Self::session_project) {
            shown.push(project.to_owned());
        }
        shown.push(Self::short_session_id(&session.id).to_owned());

        let mut search = vec![session.id.clone()];
        if let Some(cwd) = &session.cwd {
            search.push(cwd.clone());
            let display = crate::transcript::display_path(std::path::Path::new(cwd));
            if display != *cwd {
                search.push(display);
            }
        }
        if !extra_search.is_empty() {
            search.push(extra_search.to_owned());
        }
        (shown.join(" · "), search.join(" "))
    }

    /// Root view items: only non-delegated sessions, including the current
    /// root for child access. Delegated metadata never participates here.
    fn root_session_items(&self, catalog: &SessionCatalog) -> Vec<Item> {
        catalog
            .entries
            .iter()
            .filter(|session| !session.delegated)
            .map(|session| {
                let (detail, search) = Self::session_metadata(session, "");
                Item {
                    label: Self::session_label(session),
                    badge: if self.attached_session() == Some(session.id.as_str()) {
                        Some(("current".into(), Tone::Info))
                    } else if session.live {
                        Some(("open here".into(), Tone::Warning))
                    } else {
                        None
                    },
                    detail,
                    search,
                    value: session.id.clone(),
                }
            })
            .collect()
    }

    /// One root's flat descendants. The bridge resolves nested lineage into
    /// `resume_id = root.id`; unresolved/cyclic rows have no root and are
    /// hidden here rather than offered as independent writers.
    fn child_session_items(&self, catalog: &SessionCatalog, root_id: &str) -> Vec<Item> {
        catalog
            .entries
            .iter()
            .filter(|session| session.delegated && session.resume_id.as_deref() == Some(root_id))
            .map(|session| {
                let (mut detail, search) = Self::session_metadata(session, root_id);
                detail.push_str(&format!(" · Enter opens root {root_id}"));
                Item {
                    label: Self::session_label(session),
                    badge: if self.attached_session() == Some(session.id.as_str()) {
                        Some(("current".into(), Tone::Info))
                    } else {
                        Some(("subagent".into(), Tone::Info))
                    },
                    detail,
                    search,
                    value: session.id.clone(),
                }
            })
            .collect()
    }

    /// Root picker title and counts, independent of the delegated cap.
    fn sessions_root_title(&self, catalog: &SessionCatalog) -> String {
        let shown = catalog.shown_roots();
        let total = catalog.root_total.max(shown);
        let mut title = "Sessions".to_owned();
        if total > shown {
            title.push_str(&format!(" · Showing {shown} of {total} sessions"));
        } else if shown > 0 {
            title.push_str(&format!(
                " · {shown} root{}",
                if shown == 1 { "" } else { "s" }
            ));
        }
        let delegated = catalog.delegated_total.max(catalog.shown_delegated());
        if delegated > 0 {
            let plural = if delegated == 1 { "" } else { "s" };
            if catalog.delegated_truncated() {
                title.push_str(&format!(
                    " · {} of {} subagent{plural}",
                    catalog.shown_delegated(),
                    delegated
                ));
            } else {
                title.push_str(&format!(" · {delegated} subagent{plural}"));
            }
        }
        title
    }

    /// Root no-match copy only mentions root truncation; delegated truncation
    /// says nothing about whether an unshown root matches.
    fn sessions_root_no_matches(&self, catalog: &SessionCatalog) -> String {
        if catalog
            .entries
            .iter()
            .any(|entry| !entry.delegated && Self::awaits_title(entry))
        {
            "Loading session titles…".to_owned()
        } else if catalog.roots_truncated() {
            "No match in the shown sessions — older sessions may not be listed. \
             Try /sessions <text> or /resume <ID>."
                .to_owned()
        } else {
            String::new()
        }
    }

    fn session_failure_empty(error: &str) -> String {
        format!(
            "{}\nReopen by exact ID with /resume <ID>.",
            safe_text(error)
        )
    }

    fn session_unavailable_empty() -> &'static str {
        "Sessions need the Harness bridge.\nReopen by exact ID with /resume <ID>."
    }

    fn sessions_root_empty(&self, catalog: &SessionCatalog) -> String {
        match &self.sessions_feed {
            SessionsFeed::Failed(error) => Self::session_failure_empty(error),
            SessionsFeed::Unavailable => Self::session_unavailable_empty().into(),
            SessionsFeed::Ready if catalog.shown_roots() == 0 => {
                "No sessions in this Harness profile yet".into()
            }
            SessionsFeed::Ready => String::new(),
            SessionsFeed::Idle | SessionsFeed::Loading => "Loading sessions from Harness…".into(),
        }
    }

    fn session_feed_hint(&self, child: bool) -> String {
        let back = if child { "Esc back" } else { "Esc close" };
        match &self.sessions_feed {
            SessionsFeed::Loading => "Refreshing sessions from Harness…".into(),
            SessionsFeed::Failed(error) => {
                format!("{} · /resume <ID> exact ID · {back}", safe_text(error))
            }
            SessionsFeed::Unavailable => {
                format!("Unavailable · /resume <ID> exact ID · {back}")
            }
            SessionsFeed::Idle | SessionsFeed::Ready => {
                if child {
                    SESSION_CHILD_HINT.into()
                } else {
                    SESSION_PICKER_HINT.into()
                }
            }
        }
    }

    fn child_root_ref(&self, catalog: &SessionCatalog, root_id: &str) -> String {
        match catalog
            .entries
            .iter()
            .find(|entry| !entry.delegated && entry.id == root_id)
        {
            Some(entry) => match entry.title.as_deref().filter(|title| !title.is_empty()) {
                Some(title) if title != root_id => format!("{title} ({root_id})"),
                _ => root_id.to_owned(),
            },
            None => root_id.to_owned(),
        }
    }

    /// Child picker title: root name/ID, shown count, and honest truncation
    /// copy. The delegated cap is global, so a truncated response can never
    /// prove a root has no older descendants.
    fn child_sessions_title(
        &self,
        catalog: &SessionCatalog,
        root_id: &str,
        shown: usize,
    ) -> String {
        let root_ref = self.child_root_ref(catalog, root_id);
        if catalog.delegated_truncated() {
            // Put counts and the cap warning first so narrow dialogs cannot
            // clip them behind a long root reference. The global cap totals
            // are reported because a parent's complete count is unavailable.
            format!(
                "{shown} shown · subagent list limited ({} of {} in list) · Subagents of {root_ref}",
                catalog.shown_delegated(),
                catalog.delegated_total.max(catalog.shown_delegated())
            )
        } else {
            format!("Subagents of {root_ref} · {shown} shown")
        }
    }

    fn child_sessions_empty(&self, catalog: &SessionCatalog, root_id: &str) -> String {
        match &self.sessions_feed {
            SessionsFeed::Failed(error) => Self::session_failure_empty(error),
            SessionsFeed::Unavailable => Self::session_unavailable_empty().into(),
            SessionsFeed::Loading | SessionsFeed::Idle => "Loading sessions from Harness…".into(),
            SessionsFeed::Ready if catalog.delegated_truncated() => format!(
                "0 shown · subagent list limited ({} of {} in list)\n{} may have older subagents; Harness returned only the newest subagents.",
                catalog.shown_delegated(),
                catalog.delegated_total.max(catalog.shown_delegated()),
                self.child_root_ref(catalog, root_id)
            ),
            SessionsFeed::Ready => format!(
                "No subagents listed for {}.",
                self.child_root_ref(catalog, root_id)
            ),
        }
    }

    fn child_sessions_no_matches(&self, catalog: &SessionCatalog, root_id: &str) -> String {
        if catalog.entries.iter().any(|entry| {
            entry.delegated
                && entry.resume_id.as_deref() == Some(root_id)
                && Self::awaits_title(entry)
        }) {
            "Loading session titles…".into()
        } else if catalog.delegated_truncated() {
            format!(
                "No match in the shown subagents · subagent list limited ({} of {} in list)",
                catalog.shown_delegated(),
                catalog.delegated_total.max(catalog.shown_delegated())
            )
        } else {
            "No matching subagents".into()
        }
    }

    fn session_root_listed(&self, root_id: &str) -> bool {
        self.sessions
            .entries
            .iter()
            .any(|entry| !entry.delegated && entry.id == root_id)
    }

    /// Whether the current picker catalog can be treated as a completed
    /// listing (an unavailable bridge is an explicit terminal state).
    fn sessions_view_complete(&self) -> bool {
        self.sessions_complete || matches!(self.sessions_feed, SessionsFeed::Unavailable)
    }

    fn previous_root_missing(&self) -> bool {
        self.previous_session
            .as_deref()
            .is_some_and(|previous| !self.session_root_listed(previous))
    }

    /// Whether an untouched root highlight is waiting for the refresh that can
    /// surface the preferred previous root.
    fn root_awaits_previous_refresh(&self, root_touched: bool) -> bool {
        !root_touched && self.sessions_refreshing && self.previous_root_missing()
    }

    /// An untouched provisional highlight must not dispatch any session (not
    /// even the currently attached one) while the refresh that can surface the
    /// preferred previous root is pending.
    fn provisional_root_awaiting_refresh(&self) -> bool {
        matches!(
            &self.modal,
            Some(Modal::Sessions(view))
                if view.child.is_none() && self.root_awaits_previous_refresh(view.root_touched)
        )
    }

    /// Provisional highlight until the user moves or filters: previous
    /// really-attached root if listed, otherwise the first non-current root
    /// when attached, otherwise the failed startup target for an explicit
    /// retry. "Resumable" is simply any listed non-delegated root.
    fn preferred_session_root(&self, catalog: &SessionCatalog) -> Option<String> {
        let roots: Vec<&SessionEntry> = catalog
            .entries
            .iter()
            .filter(|entry| !entry.delegated)
            .collect();
        if roots.is_empty() {
            return None;
        }
        if let Some(previous) = self.previous_session.as_deref()
            && roots.iter().any(|entry| entry.id == previous)
        {
            return Some(previous.to_owned());
        }
        if let Some(current) = self.attached_session() {
            if let Some(other) = roots.iter().find(|entry| entry.id != current) {
                return Some(other.id.clone());
            }
            if roots.iter().any(|entry| entry.id == current) {
                return Some(current.to_owned());
            }
        } else if !self.info.session.is_empty()
            && roots.iter().any(|entry| entry.id == self.info.session)
        {
            // Unattached after a failed startup resume: focus the target so
            // Enter is an explicit retry, without calling it "current".
            return Some(self.info.session.clone());
        }
        roots.first().map(|entry| entry.id.clone())
    }

    /// One projection drives first open, refresh and return from conflict.
    /// Complete successful listings reconcile by stable ID and may invalidate
    /// a vanished deliberate selection; a provisional highlight follows
    /// refreshed data until the user moves or filters.
    fn project_session_view(&self, view: &mut SessionsModal, complete: bool) -> Option<String> {
        let catalog = &self.sessions;
        let mut notice = None;
        let selected_root_before = view.root.current().map(|item| item.value.clone());

        let root_items = self.root_session_items(catalog);
        view.root.refresh_items(root_items);
        if complete
            && view.root_touched
            && view.root.selection_lost()
            && selected_root_before.is_some()
            && !matches!(self.sessions_feed, SessionsFeed::Unavailable)
        {
            notice = Some("That session is no longer listed · choose another".into());
        }

        view.root.title = self.sessions_root_title(catalog);
        view.root.hint = if self.root_awaits_previous_refresh(view.root_touched) {
            if view.root.items.len() > 1 {
                SESSION_REFRESH_HINT.into()
            } else {
                SESSION_REFRESH_WAIT_HINT.into()
            }
        } else {
            self.session_feed_hint(false)
        };
        view.root.empty = self.sessions_root_empty(catalog);
        view.root.no_matches = self.sessions_root_no_matches(catalog);

        if !view.root_touched
            && let Some(preferred) = self.preferred_session_root(catalog)
        {
            view.root.select_value(&preferred);
        }

        if let Some(mut child) = view.child.take() {
            let root_exists = catalog
                .entries
                .iter()
                .any(|entry| !entry.delegated && entry.id == child.root_id);
            if !root_exists {
                if !matches!(self.sessions_feed, SessionsFeed::Unavailable) {
                    notice = Some("That session is no longer listed · choose another".into());
                }
            } else {
                let items = self.child_session_items(catalog, &child.root_id);
                child.picker.refresh_items(items);
                let shown = child.picker.items.len();
                child.picker.title = self.child_sessions_title(catalog, &child.root_id, shown);
                child.picker.hint = self.session_feed_hint(true);
                child.picker.empty = self.child_sessions_empty(catalog, &child.root_id);
                child.picker.no_matches = self.child_sessions_no_matches(catalog, &child.root_id);
                view.child = Some(child);
            }
        }
        notice
    }

    pub(super) fn project_open_sessions(&mut self, complete: bool) -> Option<String> {
        if !matches!(self.modal, Some(Modal::Sessions(_))) {
            return None;
        }
        let Some(Modal::Sessions(mut view)) = self.modal.take() else {
            return None;
        };
        let notice = self.project_session_view(&mut view, complete);
        self.modal = Some(Modal::Sessions(view));
        notice
    }

    pub(super) fn reconcile_restored_sessions(&mut self) {
        if !matches!(self.modal, Some(Modal::Sessions(_))) {
            return;
        }
        let complete = self.sessions_view_complete();
        if let Some(notice) = self.project_open_sessions(complete) {
            self.notify(notice, Tone::Warning);
        }
    }

    /// Whether a background listing may be armed or sent now.
    fn sessions_prefetch_eligible(&self) -> bool {
        self.first_frame
            && self.bridge
            && self.connection == Connection::Ready
            && self.launch.is_none()
            && self.modal.is_none()
            && self.interactions.is_empty()
            && !self.replaying
            && !self.busy()
            && self.compacting.is_none()
            && !self.shell_running()
            && !matches!(
                self.voice_state,
                voice::State::Recording | voice::State::Finalizing
            )
            && !self.sessions_complete
            && !self.sessions_refreshing
    }

    /// Rearms the one-shot prefetch after input or an applied update. Once it
    /// was attempted, nothing re-arms it; losing eligibility cancels a due
    /// time before it fires.
    pub(super) fn refresh_sessions_prefetch(&mut self, now: Instant) {
        if self.sessions_prefetch == SessionsPrefetch::Done {
            return;
        }
        self.sessions_prefetch = if self.sessions_prefetch_eligible() {
            SessionsPrefetch::Scheduled(now + SESSIONS_PREFETCH_IDLE)
        } else {
            SessionsPrefetch::Idle
        };
    }

    /// Records the first submitted frame; prefetch waits for it so boot and
    /// the first draw are untouched.
    pub fn first_frame_submitted(&mut self, now: Instant) {
        self.first_frame = true;
        self.refresh_sessions_prefetch(now);
    }

    pub(super) fn sessions_prefetch_deadline(&self) -> Option<Instant> {
        match self.sessions_prefetch {
            SessionsPrefetch::Scheduled(at) => Some(at),
            _ => None,
        }
    }

    /// Fires the background listing once its quiet window has passed. The
    /// ordinary listing path populates the cache and coalesces with a picker
    /// opened while it is in flight.
    pub(super) fn sessions_prefetch_tick(&mut self, now: Instant) {
        let SessionsPrefetch::Scheduled(at) = self.sessions_prefetch else {
            return;
        };
        if now < at {
            return;
        }
        if !self.sessions_prefetch_eligible() {
            self.sessions_prefetch = SessionsPrefetch::Idle;
            return;
        }
        self.sessions_prefetch = SessionsPrefetch::Done;
        self.sessions_refreshing = true;
        self.effects.push(Effect::Control(Control::Sessions));
    }

    pub(super) fn open_sessions_picker(&mut self) -> Option<Effect> {
        self.sessions_feed = if self.sessions_complete {
            // Cached rows are usable immediately; the refresh updates them.
            SessionsFeed::Ready
        } else if !self.bridge && self.sessions.entries.is_empty() {
            SessionsFeed::Unavailable
        } else {
            SessionsFeed::Loading
        };
        let picker = Picker::new(
            &self.sessions_root_title(&self.sessions),
            &self.session_feed_hint(false),
            &self.sessions_root_empty(&self.sessions),
        )
        .filter_hint(SESSION_FILTER_HINT)
        .stacked()
        .max_width(SESSION_PICKER_MAX_WIDTH)
        .steady();
        self.cancel_selection();
        self.tool_inspector = None;
        self.modal = Some(Modal::Sessions(Box::new(SessionsModal::new(picker))));
        if !self.sessions_refreshing {
            // This open rereads titles, so an older batch no longer counts.
            // An open that joins a refresh in flight also keeps its batch.
            self.sessions_titles_pending = None;
            // Another window may have retitled a session since it was read, so
            // cached titles stay on screen but are read again as rows show.
            for entry in &mut self.sessions.entries {
                entry.title_loaded = false;
                entry.title_unavailable = false;
            }
        }
        self.sessions_refreshing = true;
        let complete = self.sessions_view_complete();
        if let Some(notice) = self.project_open_sessions(complete) {
            self.notify(notice, Tone::Warning);
        }
        Some(Effect::Control(Control::Sessions))
    }

    fn open_session_child(&mut self, root_id: String) {
        if !matches!(self.modal, Some(Modal::Sessions(_))) {
            return;
        }
        let Some(Modal::Sessions(mut view)) = self.modal.take() else {
            return;
        };
        let picker = Picker::new(
            &self.child_sessions_title(&self.sessions, &root_id, 0),
            &self.session_feed_hint(true),
            &self.child_sessions_empty(&self.sessions, &root_id),
        )
        .filter_hint(SESSION_CHILD_FILTER_HINT)
        .stacked()
        .max_width(SESSION_PICKER_MAX_WIDTH)
        .steady();
        view.child = Some(SessionChildPicker { root_id, picker });
        view.root_touched = true;
        let complete = self.sessions_view_complete();
        let notice = self.project_session_view(&mut view, complete);
        self.modal = Some(Modal::Sessions(view));
        if let Some(notice) = notice {
            self.notify(notice, Tone::Warning);
        }
    }

    pub fn session_started(&mut self, session: String) {
        self.commit_session(session, false);
    }

    /// Only a new, untouched session has space for the welcome artwork.
    /// A replay, a notice or even hidden reasoning is already content.
    pub(crate) fn fresh_session(&self) -> bool {
        matches!(self.connection, Connection::Connecting | Connection::Ready)
            && !self.session_live
            && !self.busy()
            && !self.replaying
            && self.live.is_none()
            && self.transcript.header_only()
    }

    /// Attach commits any in-flight composer swap. This is the single
    /// commit point: reached from `SessionChanged` updates (fresh or resumed),
    /// the `/new` effect in main (`session_started`), and session reopening.
    pub(super) fn commit_session(&mut self, session: String, resumed: bool) {
        // A switch that was begun swapped the prompt then; the first session
        // starts under the prompt that is already there.
        let current = &self.info.session;
        if self.switch_stash.is_none() && !current.is_empty() && *current != session {
            self.leave_pasting();
        }
        self.commit_switch();
        self.cancel_selection();
        self.voice_cancel();
        self.pending_session_view = None;
        // The transport retired both with the old attachment.
        self.sessions_refreshing = false;
        self.sessions_titles_pending = None;
        self.find = None;
        let outgoing = std::mem::take(&mut self.info.session);
        if self.session_attached && !outgoing.is_empty() && outgoing != session {
            self.previous_session = Some(outgoing);
        }
        self.info.session = session;
        self.session_attached = true;
        self.cwd_pending = false;
        // Before what waits returns to the draft, which must not be a history
        // entry then: this history goes with its session.
        let stashed = self.settle_draft();
        let unrun = self.leave_shell();
        if resumed {
            // A reopened session's directory is not the launch cwd.
            // Keep it explicitly unknown until the SDK cwd read lands.
            self.info.cwd = CWD_UNCONFIRMED.into();
        } else {
            self.info.cwd.clone_from(&self.launch_cwd);
        }
        self.info.model.clone_from(&self.launch_model);
        self.connection = Connection::Ready;
        self.model_change = ModelChange::Stable;
        self.effort_change = false;
        self.admitting = false;
        self.shortcut_submission = false;
        self.compacting = None;
        // Ready, idle and not compacting: `set_running` resyncs the clock
        // through `sync_activity_clock`, which stops it here.
        self.set_running(false);
        self.turn_output = false;
        self.token_display.reset();
        self.submitted.clear();
        self.submitted_images = 0;
        self.submitted_image_ids.clear();
        self.uncertain_submission = None;
        self.late_command = None;
        self.submission = Submitted::Prompt;
        // Composer and staged attachments are swapped at dispatch time,
        // so they already belong to the attaching session here:
        // a resumed session's restored stash, a fresh session's empty
        // composer, or text typed while a startup resume was in flight.
        // Nothing is cleared on attach.
        self.history.clone_from(&self.past);
        self.history_base = 0;
        self.history_edits.clear();
        self.prompted = false;
        self.skills = SkillMenu::default();
        self.files.cancel();
        self.recalling = None;
        self.reset_work();
        self.desks.clear();
        if matches!(self.modal, Some(Modal::Work(_))) {
            // The old watch dies with the old attachment in the transport.
            self.modal = None;
        }
        self.dismiss_modal();
        self.popup = 0;
        self.interactions
            .retain(|interaction| matches!(interaction, Interaction::Auth { .. }));
        self.permission.clear();
        self.reset_permission_change();
        self.permission_refresh = false;
        self.plan_mode = false;
        self.effort = None;
        self.reasoning_cycle = None;
        self.reasoning_flash = None;
        self.context = None;
        self.context_refresh_after = false;
        self.context_verified = true;
        self.context_turn_started = false;
        self.context_turn_saw_activity = false;
        self.clear_cache();
        self.session_live = false;
        self.observed_todos = None;
        self.info_for.clear();
        self.clear_live();
        self.replaying = false;
        self.older_anchor = None;
        self.transcript.clear();
        self.transcript.push(Cell::Header(self.info.clone()));
        self.viewport.follow_tail();
        self.tool_jump = None;
        self.run_jump = None;
        self.anchor = None;
        self.live_anchor = None;
        self.forget_stream_expansion();
        self.finished = None;
        self.turn_verbs.clear();
        self.verb_since = None;
        self.queue.clear();
        self.steers.session_reset();
        self.usage = (0, 0);
        self.title.clear();
        if resumed {
            self.whale = Whale::Hidden;
            self.session_live = true;
            self.connection = Connection::Resuming;
            self.restart_activity_clock();
            self.toast = None;
            self.push(Cell::Notice(if self.bridge {
                "Resumed this session.".into()
            } else {
                "Resumed this session. Harness keeps its history, but without the bridge \
                 earlier messages are not shown here."
                    .into()
            }));
            self.refresh_context_and_cache();
        } else {
            self.whale = Whale::start();
            self.notify("New Harness session", Tone::Info);
        }
        self.report_unrun(unrun);
        // Said again: the messages above took its place.
        if stashed {
            self.notify_stashed();
        }
    }

    /// Keys for the Sessions modal view model. Toggles (Ctrl+S, Left, Right,
    /// Esc) act only on exact Press events; provider editor and other pickers
    /// never reach this seam.
    pub(super) fn session_modal_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let press = key.kind == KeyEventKind::Press;
        let ctrl_s =
            key.modifiers == KeyModifiers::CONTROL && matches!(key.code, KeyCode::Char('s' | 'S'));
        let plain_right = key.modifiers == KeyModifiers::NONE && key.code == KeyCode::Right;
        let plain_left = key.modifiers == KeyModifiers::NONE && key.code == KeyCode::Left;

        if ctrl_s || plain_right || plain_left {
            if !press {
                return None;
            }
            if ctrl_s || plain_left {
                if let Some(Modal::Sessions(view)) = &mut self.modal
                    && view.child.is_some()
                {
                    view.child = None;
                    return None;
                }
                if !ctrl_s {
                    return None;
                }
            }
            if plain_right
                && let Some(Modal::Sessions(view)) = &self.modal
                && view.child.is_some()
            {
                return None;
            }
            let root_id = match &self.modal {
                Some(Modal::Sessions(view)) if view.child.is_none() => {
                    view.root.visible_current().map(|item| item.value.clone())
                }
                _ => None,
            };
            if let Some(root_id) = root_id
                && self.session_root_listed(&root_id)
            {
                self.open_session_child(root_id);
            }
            return None;
        }

        if key.code == KeyCode::Esc {
            if !press {
                return None;
            }
            let in_child =
                matches!(&self.modal, Some(Modal::Sessions(view)) if view.child.is_some());
            if in_child {
                let root_hint = self.session_feed_hint(false);
                if let Some(Modal::Sessions(view)) = &mut self.modal {
                    view.child = None;
                    view.root.hint = root_hint;
                }
            } else {
                self.dismiss_modal();
            }
            return None;
        }

        if key.code == KeyCode::Enter {
            if !press {
                return None;
            }
            return self.session_enter();
        }

        let ready_hint = self.session_feed_hint(false);
        let choice = {
            let Some(Modal::Sessions(view)) = &mut self.modal else {
                return None;
            };
            if let Some(child) = &mut view.child {
                child.picker.key(key)
            } else {
                let before_query = view.root.query.text().to_owned();
                let before_value = view.root.current().map(|item| item.value.clone());
                let choice = view.root.key(key);
                if view.root.query.text() != before_query
                    || view.root.current().map(|item| item.value.clone()) != before_value
                {
                    view.root_touched = true;
                    view.root.hint = ready_hint;
                }
                choice
            }
        };
        match choice {
            Choice::Stay => None,
            Choice::Close => {
                self.dismiss_modal();
                None
            }
            Choice::Chose(_) => self.session_enter(),
        }
    }

    fn record_attempted_root_selection(&mut self) {
        if let Some(Modal::Sessions(view)) = &mut self.modal {
            view.root_touched = true;
        }
    }

    /// Enter in either Sessions view. Selections are revalidated by stable ID
    /// against the latest projected catalog before `pick_session`; hidden,
    /// lost, stale or reparented rows never open another root.
    fn session_enter(&mut self) -> Option<Effect> {
        let (child_root, selected) = {
            let Some(Modal::Sessions(view)) = &self.modal else {
                return None;
            };
            match &view.child {
                Some(child) => (
                    Some(child.root_id.clone()),
                    child
                        .picker
                        .visible_current()
                        .map(|item| item.value.clone()),
                ),
                None => (
                    None,
                    view.root.visible_current().map(|item| item.value.clone()),
                ),
            }
        };
        let selected = selected?;

        if child_root.is_none() && self.provisional_root_awaiting_refresh() {
            self.notify("Refreshing sessions from Harness…", Tone::Info);
            return None;
        }

        if let Some(root_id) = child_root {
            let (root_ok, child_ok) = {
                let catalog = &self.sessions;
                let root_ok = catalog
                    .entries
                    .iter()
                    .any(|entry| !entry.delegated && entry.id == root_id);
                let child_ok = catalog.entries.iter().any(|entry| {
                    entry.id == selected
                        && entry.delegated
                        && entry.resume_id.as_deref() == Some(root_id.as_str())
                });
                (root_ok, child_ok)
            };
            if !root_ok {
                let mut notice =
                    Some("That session is no longer listed · choose another".to_owned());
                if let Some(Modal::Sessions(mut view)) = self.modal.take() {
                    view.child = None;
                    view.root.invalidate_selection();
                    let complete = self.sessions_view_complete();
                    if let Some(fresh) = self.project_session_view(&mut view, complete) {
                        notice = Some(fresh);
                    }
                    self.modal = Some(Modal::Sessions(view));
                }
                if let Some(notice) = notice {
                    self.notify(notice, Tone::Warning);
                }
                return None;
            }
            if !child_ok {
                let complete = self.sessions_complete;
                let _ = self.project_open_sessions(complete);
                self.notify(
                    "That subagent is no longer listed under this session",
                    Tone::Warning,
                );
                return None;
            }
            if self.attached_session() == Some(root_id.as_str()) {
                self.dismiss_modal();
                self.notify("That is the current session", Tone::Info);
                return None;
            }
            self.record_attempted_root_selection();
            let effect = self.pick_session(root_id, None);
            if effect.is_some() {
                self.push(Cell::Notice("Opening the subagent’s root session.".into()));
            }
            return effect;
        }

        let root_id = match self
            .sessions
            .entries
            .iter()
            .find(|entry| !entry.delegated && entry.id == selected)
        {
            Some(entry) => entry.id.clone(),
            None => {
                let complete = self.sessions_complete;
                let _ = self.project_open_sessions(complete);
                self.notify(
                    "That session is no longer listed · choose another",
                    Tone::Warning,
                );
                return None;
            }
        };
        self.record_attempted_root_selection();
        self.pick_root_session(&root_id)
    }

    pub(super) fn resume_conflicted(&mut self, session: String, message: &str, startup: bool) {
        // The switch stays in flight behind the dialog: retry
        // commits it, backing out rolls it back (dismiss_modal).
        self.connection = if startup {
            Connection::Unattached
        } else {
            Connection::Ready
        };
        self.sync_activity_clock();
        if matches!(self.picker_kind(), Some(PickerKind::Themes { .. })) {
            self.dismiss_modal();
        }
        if matches!(self.modal, Some(Modal::Work(_))) {
            self.close_work(Instant::now());
        }
        let previous = self
            .pending_session_view
            .take()
            .or_else(|| self.modal.take())
            .map(Box::new);
        self.modal = Some(Modal::Conflict {
            session,
            message: safe_text(message),
            previous,
            in_herdr: self.herdr_pane,
        });
    }

    pub(super) fn startup_resume_failed(&mut self, reason: &str) {
        // Unattached stops the clock; `sync_activity_clock` snaps the
        // token display to the confirmed total whenever it does. A
        // retry chosen from an in-app picker or review must restore
        // that initiating view while keeping the connection unattached.
        self.restore_failed_switch(Connection::Unattached);
        self.push(Cell::Error(safe_text(reason)));
        self.push(Cell::Notice(
            "Use /new to start a fresh session, or /resume to retry.".into(),
        ));
        self.viewport.follow_tail();
    }

    pub(super) fn sessions_listed(&mut self, result: Result<SessionCatalog, String>) {
        match result {
            Ok(sessions) => {
                self.sessions = merge_ready_catalog(&self.sessions, sessions);
                self.sessions_complete = true;
                self.sessions_refreshing = false;
                self.sessions_feed = SessionsFeed::Ready;
                if let Some(notice) = self.project_open_sessions(true) {
                    self.notify(notice, Tone::Warning);
                }
                self.continue_latest();
            }
            Err(error) => {
                // A foreground failure was already attempted; never retry it
                // later as a silent background prefetch.
                self.sessions_prefetch = SessionsPrefetch::Done;
                if self.launch.as_ref().is_some_and(|launch| launch.listing) {
                    self.launch = None;
                    self.notify_failure(&format!("Could not find the latest session: {error}"));
                }
                self.sessions_refreshing = false;
                self.sessions_feed = SessionsFeed::Failed(error);
                if let Some(notice) = self.project_open_sessions(false) {
                    self.notify(notice, Tone::Warning);
                }
            }
        }
    }

    /// Asks the bridge for exact titles of the rows the picker will show next.
    /// The visibility demand comes from the frame that was just drawn; a
    /// non-empty filter asks for every unloaded row in the active view so
    /// filtering by title can still find rows whose title is not loaded yet.
    pub(crate) fn demand_visible_session_titles(&mut self) -> Option<Effect> {
        if !self.bridge || self.sessions_titles_pending.is_some() {
            return None;
        }
        let Some(Modal::Sessions(view)) = &self.modal else {
            return None;
        };
        let picker = view.active();
        let candidates = if picker.query.text().is_empty() {
            picker.rendered_values()
        } else {
            picker.items.iter().map(|item| item.value.clone()).collect()
        };
        let mut ids = Vec::new();
        for id in candidates {
            if ids.len() >= SESSION_TITLE_BATCH {
                break;
            }
            if ids.contains(&id) {
                continue;
            }
            let Some(entry) = self.sessions.entries.iter().find(|entry| entry.id == id) else {
                continue;
            };
            if entry.title_loaded {
                continue;
            }
            ids.push(id);
        }
        if ids.is_empty() {
            return None;
        }
        self.sessions_title_request = self.sessions_title_request.wrapping_add(1);
        let request_id = self.sessions_title_request;
        self.sessions_titles_pending = Some((request_id, ids.clone()));
        Some(Effect::Control(Control::SessionTitles { request_id, ids }))
    }

    pub(super) fn session_titles_loaded(
        &mut self,
        request_id: u64,
        result: Result<Vec<SessionTitle>, String>,
    ) {
        let Some((pending, ids)) = self.sessions_titles_pending.take() else {
            return;
        };
        if pending != request_id {
            self.sessions_titles_pending = Some((pending, ids));
            return;
        }
        let rows = result.unwrap_or_default();
        let mut changed = false;
        for id in &ids {
            let Some(entry) = self
                .sessions
                .entries
                .iter_mut()
                .find(|entry| entry.id == *id && !entry.title_loaded)
            else {
                continue;
            };
            match rows.iter().find(|row| row.id == *id) {
                Some(row) if !row.unavailable => {
                    entry.title = row.title.clone().filter(|title| !title.is_empty());
                    entry.title_unavailable = false;
                }
                // A failed recheck keeps the title the row already shows.
                _ => entry.title_unavailable = entry.title.is_none(),
            }
            entry.title_loaded = true;
            changed = true;
        }
        if changed {
            let complete = self.sessions_view_complete();
            if let Some(notice) = self.project_open_sessions(complete) {
                self.notify(notice, Tone::Warning);
            }
        }
    }

    /// Keeps a cached picker row current when Harness reports the attached
    /// session's live title change. Replayed history can carry older title
    /// events, so only live non-empty titles update the transient catalog.
    pub(super) fn note_session_title(&mut self, title: &str) {
        if self.replaying || title.is_empty() {
            return;
        }
        let id = &self.info.session;
        let title = Some(title.to_owned());
        let changed = {
            let Some(entry) = self
                .sessions
                .entries
                .iter_mut()
                .find(|entry| entry.id == *id)
            else {
                return;
            };
            let changed = entry.title != title || entry.title_unavailable || !entry.title_loaded;
            entry.title_unavailable = false;
            entry.title_loaded = true;
            entry.title = title;
            changed
        };
        if changed {
            let complete = self.sessions_view_complete();
            if let Some(notice) = self.project_open_sessions(complete) {
                self.notify(notice, Tone::Warning);
            }
        }
    }

    pub(super) fn session_changed(&mut self, session: String, resumed: bool) {
        crate::phase::mark(
            "session_changed_applied",
            format_args!("resumed={}", u8::from(resumed)),
        );
        self.commit_session(session, resumed);
        // Pending search navigation belongs to its target session
        // only; attaching anywhere else abandons it.
        if self
            .pending_search_navigation
            .as_ref()
            .is_some_and(|(target, _)| *target != self.info.session)
        {
            self.pending_search_navigation = None;
        }
    }
}
