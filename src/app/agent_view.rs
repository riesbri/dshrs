//! A subagent's conversation in place of the main agent's.
//!
//! The attached session's page stays in `App`'s own fields, where updates are
//! applied. The subagent has a `Page` of the same fields, which is swapped in
//! only while a key, a mouse report or a frame is handled, so scrolling,
//! selection, find and editing work on whichever conversation is on screen.

use super::{
    App, Browsing, Committing, Effect, InfoFor, LiveLayout, SteerPresentation, Tone, WordClick,
    agent_facts::Facts, submission::prompt_text,
};
use crate::{
    attachments::Image,
    commands,
    composer::Composer,
    composer_selection::ComposerSelection,
    conversation::Entry,
    display::{safe_text, safe_text_owned},
    find::Find,
    live::Live,
    prompt_history::Prompt,
    select::Selection,
    transcript::{Anchor, Arrivals, Cell, RenderedContent, Transcript},
    transport::{Control, Stream},
    viewport::Viewport,
    work::{
        conversation::{ConversationUpdate, Status, Step, Target},
        model::{ActionStatus, WorkCall},
        store::next_request_id,
    },
};
use std::{collections::VecDeque, time::Instant};

macro_rules! page {
    ($($field:ident: $kind:ty,)*) => {
        /// What one conversation on screen keeps for itself.
        struct Page {
            $($field: $kind,)*
        }

        impl App {
            fn swap_page(&mut self, page: &mut Page) {
                $(std::mem::swap(&mut self.$field, &mut page.$field);)*
                // The scroll settings are the user's, not a conversation's.
                self.viewport.set_scrolling_like(&page.viewport);
            }
        }
    };
}

page! {
    transcript: Transcript,
    viewport: Viewport,
    tool_jump: Option<String>,
    run_jump: Option<u64>,
    anchor: Option<Anchor>,
    seen: Arrivals,
    last_toggle: Option<((u16, u16), Instant)>,
    selection: Selection,
    composer_selection: ComposerSelection,
    click_press: Option<((u16, u16), Instant)>,
    click_find_pinned: bool,
    last_word_click: Option<WordClick>,
    find: Option<Find>,
    live: Option<Live>,
    live_rows: RenderedContent,
    live_tail: usize,
    live_layout: Option<LiveLayout>,
    live_thought_expanded: bool,
    live_owner: Option<u64>,
    live_epoch: u64,
    live_rows_epoch: u64,
    live_anchor: Option<usize>,
    live_source: u64,
    held_calls: Vec<String>,
    expanded_commits: VecDeque<u64>,
    retired_expanded: bool,
    recent_commits: VecDeque<(u64, Vec<u64>)>,
    committing: Option<Committing>,
    draft: Composer,
    browsing: Option<Browsing>,
    history_edits: Vec<(usize, Composer)>,
    staged: Vec<Image>,
    staged_ids: Vec<u64>,
    steers: SteerPresentation,
    popup: usize,
}

impl Page {
    fn new(viewport: &Viewport, draft: Composer) -> Self {
        let mut own = Viewport::default();
        own.set_scrolling_like(viewport);
        Self {
            transcript: Transcript::new(super::TRANSCRIPT_CELLS),
            viewport: own,
            tool_jump: None,
            run_jump: None,
            anchor: None,
            seen: Arrivals::default(),
            last_toggle: None,
            selection: Selection::default(),
            composer_selection: ComposerSelection::default(),
            click_press: None,
            click_find_pinned: false,
            last_word_click: None,
            find: None,
            live: None,
            live_rows: RenderedContent::default(),
            live_tail: 0,
            live_layout: None,
            live_thought_expanded: false,
            live_owner: None,
            live_epoch: 0,
            live_rows_epoch: 0,
            live_anchor: None,
            live_source: 0,
            held_calls: Vec::new(),
            expanded_commits: VecDeque::new(),
            retired_expanded: false,
            recent_commits: VecDeque::new(),
            committing: None,
            draft,
            browsing: None,
            history_edits: Vec::new(),
            staged: Vec::new(),
            staged_ids: Vec::new(),
            steers: SteerPresentation::default(),
            popup: 0,
        }
    }
}

/// Before the text of a message that may not have arrived.
const UNCERTAIN: &str = "unconfirmed: ";
pub(super) const HIDDEN_COMMAND: &str =
    "Slash commands must be visible, single-line text · draft kept";

/// Puts a refused message back before what was typed since.
fn put_back(draft: &mut Composer, message: &Composer) -> bool {
    let separator = if draft.is_empty() { "" } else { "\n" };
    draft.splice_recovered(0..0, message, "", separator)
}

/// A message on its way: Harness has not said that the subagent read it.
struct Message {
    request_id: u64,
    id: Option<String>,
    text: String,
    /// What waits above the prompt: the text, marked if it is uncertain.
    label: String,
    /// As it was typed, to put back when Harness refuses it.
    draft: Composer,
    /// Harness never answered: it may or may not arrive.
    uncertain: bool,
}

/// A prompt it read before Harness's answer said which message that was.
struct EarlyRead {
    id: Option<String>,
    /// Its text, if it was read while it was watched.
    live: Option<String>,
}

/// What a subagent's composer keeps while another conversation is on screen.
#[derive(Default)]
struct Desk {
    draft: Composer,
    messages: Vec<Message>,
}

/// The subagents' composers of this session, by child session id.
#[derive(Default)]
pub(super) struct Desks(Vec<(String, Desk)>);

pub struct AgentView {
    target: Target,
    status: Status,
    /// When it was opened; its animations count from there.
    pub since: Instant,
    /// The subagent's page, or the main one while the subagent's is swapped in.
    page: Page,
    entered: bool,
    messages: Vec<Message>,
    early: Vec<EarlyRead>,
    pub(super) facts: Facts,
    /// The user stepped in, so the end of its turn is worth a word.
    stepped_in: bool,
}

impl AgentView {
    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub(super) fn facts(&self) -> &Facts {
        &self.facts
    }
}

impl App {
    /// The subagent whose conversation is open. An approval or question shows
    /// the main one until it is answered.
    pub fn agent_view(&self) -> Option<&AgentView> {
        self.view
            .as_deref()
            .filter(|_| self.interactions.is_empty())
    }

    pub fn viewing(&self) -> bool {
        self.agent_view().is_some()
    }

    /// Messages the subagent on screen has not read yet.
    pub(super) fn agent_messages(&self) -> impl Iterator<Item = &str> {
        let view = self.agent_view().into_iter();
        view.flat_map(|view| view.messages.iter().map(|message| message.label.as_str()))
    }

    /// Runs `f` on the conversation on screen.
    pub fn on_page<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        if self.viewing() {
            self.on_agent_page(f)
        } else {
            f(self)
        }
    }

    /// Runs `f` on the subagent's page, on screen or not. `f` may close it.
    fn on_agent_page<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let entered = self.view.as_ref().is_some_and(|view| !view.entered);
        self.turn_page(true);
        let result = f(self);
        if entered {
            self.turn_page(false);
        }
        result
    }

    fn turn_page(&mut self, enter: bool) {
        if let Some(mut view) = self.view.take_if(|view| view.entered != enter) {
            self.swap_page(&mut view.page);
            view.entered = enter;
            self.view = Some(view);
        }
    }

    /// The page on screen while it is not swapped in.
    fn resting_page(&self) -> Option<&Page> {
        let view = self.agent_view().filter(|view| !view.entered)?;
        Some(&view.page)
    }

    pub(super) fn shown_viewport(&self) -> &Viewport {
        self.resting_page()
            .map_or(&self.viewport, |page| &page.viewport)
    }

    pub(super) fn shown_draft(&self) -> &Composer {
        self.resting_page().map_or(&self.draft, |page| &page.draft)
    }

    pub(super) fn shown_find(&self) -> Option<&Find> {
        self.resting_page()
            .map_or(self.find.as_ref(), |page| page.find.as_ref())
    }

    pub(super) fn shown_selections(&self) -> (&ComposerSelection, &Selection) {
        self.resting_page()
            .map_or((&self.composer_selection, &self.selection), |page| {
                (&page.composer_selection, &page.selection)
            })
    }

    /// The conversation not on screen keeps its place too when the way both
    /// are shown changes.
    pub(super) fn keep_other_place(&mut self) {
        if let Some(view) = &mut self.view
            && view.page.viewport.away_from_tail()
        {
            let page = &mut view.page;
            page.anchor = page.transcript.anchor(page.viewport.displayed_top());
        }
    }

    pub(super) fn open_agent_view(&mut self, target: Target, now: Instant) {
        self.agent_list.unfocus();
        if (self.view.as_ref()).is_some_and(|view| view.target.child_id == target.child_id) {
            return;
        }
        if !self.bridge || !self.work.summary.capabilities.conversations {
            self.notify("This Harness has no subagent conversations", Tone::Warning);
            return;
        }
        self.shelve_agent_view();
        self.leave_prompt();
        // The main agent's picker must not open over a subagent, where a
        // choice in it would seem to be the subagent's.
        self.info_for
            .retain(|_, purpose| *purpose != InfoFor::Reasoning);
        let desk = self.desks.take(&target.child_id);
        let child_id = target.child_id.clone();
        self.view = Some(Box::new(AgentView {
            page: Page::new(&self.viewport, desk.draft),
            target,
            status: Status::Reading,
            since: now,
            entered: false,
            messages: desk.messages,
            early: Vec::new(),
            facts: Facts::default(),
            stepped_in: false,
        }));
        // Harness follows conversations only for a watch that is active.
        self.sync_work(now);
        self.queue_work_calls([WorkCall::Conversation {
            child_id,
            active: true,
        }]);
        self.read_agent_meters();
    }

    /// Back to the main agent's conversation. The subagent goes on, and its
    /// draft stays for the next time it is opened.
    pub(super) fn close_agent_view(&mut self, now: Instant) {
        let Some(child_id) = self.shelve_agent_view() else {
            return;
        };
        self.leave_prompt();
        // The rest of this press belongs to it: it must not go on to stop
        // the main agent.
        self.viewport.claim_escape(now);
        self.queue_work_calls([WorkCall::Conversation {
            child_id,
            active: false,
        }]);
        self.sync_work(now);
    }

    /// Puts the main page back and the subagent's composer aside.
    pub(super) fn shelve_agent_view(&mut self) -> Option<String> {
        self.turn_page(false);
        let view = *self.view.take()?;
        self.leave_agent_facts();
        let child_id = view.target.child_id;
        let desk = Desk {
            // A recalled prompt covered the draft.
            draft: (view.page.browsing).map_or(view.page.draft, |browsing| browsing.saved),
            messages: view.messages,
        };
        self.desks.put(child_id.clone(), desk);
        Some(child_id)
    }

    /// What was under way in the composer does not follow to another one.
    fn leave_prompt(&mut self) {
        self.cancel_selection();
        self.leave_pasting();
        self.voice_cancel();
        self.files.cancel();
        self.clear_armed = None;
    }

    /// Enter with a subagent on screen: the prompt goes to it.
    pub(super) fn message_agent(&mut self) -> Option<Effect> {
        if self.hold_for_paste() {
            return None;
        }
        if self.shell_draft() {
            self.refuse_beside_agent("Shell commands go to");
            return None;
        }
        if let Some(input) = commands::exact(self.draft.text()) {
            if !self.draft.is_visible_single_line() {
                self.notify(HIDDEN_COMMAND, Tone::Warning);
                return None;
            }
            if !input.command.works_beside_agents() {
                self.refuse_beside_agent(&format!("{} applies to", input.command.name()));
                return None;
            }
            return self.run_with(input.command, input.argument.to_owned());
        }
        if let Some(line) = self.plugin_command(self.draft.text()) {
            let name = line.split(' ').next().unwrap_or_default();
            self.refuse_beside_agent(&format!("{name} applies to"));
            return None;
        }
        if let Some(what) = self.agent_changing() {
            self.notify(format!("Changing the {what} · draft kept"), Tone::Warning);
            return None;
        }
        let (text, _) = prompt_text(&self.draft);
        if text.trim().is_empty() {
            return None;
        }
        if !self.work.summary.capabilities.message {
            self.notify(
                "This Harness cannot message subagents · draft kept",
                Tone::Warning,
            );
            return None;
        }
        if self.holds_unknown_command() {
            return None;
        }
        self.leave_history();
        let view = self.view.as_mut()?;
        let draft = std::mem::take(&mut self.draft);
        let request_id = next_request_id();
        view.stepped_in = true;
        view.messages.push(Message {
            request_id,
            id: None,
            text: text.clone(),
            label: text.clone(),
            draft: draft.clone(),
            uncertain: false,
        });
        let child_id = view.target.child_id.clone();
        self.remember_sent(Prompt::of(&draft));
        self.popup = 0;
        self.viewport.follow_tail();
        Some(Effect::Control(Control::Work(WorkCall::Message {
            request_id,
            child_id,
            text,
        })))
    }

    pub(super) fn refuse_beside_agent(&mut self, what: &str) {
        let refusal = format!("{what} the main agent · esc returns · draft kept");
        self.notify(refusal, Tone::Warning);
    }

    /// Harness's answer to a message; false when it answers something else.
    pub(super) fn agent_message_answered(
        &mut self,
        request_id: u64,
        status: ActionStatus,
        reason: &str,
        id: Option<&str>,
    ) -> bool {
        let sent = |message: &Message| message.request_id == request_id;
        // It may have read the message before this answer named it.
        let told = |view: &AgentView| {
            id.is_some() && view.early.iter().any(|read| read.id.as_deref() == id)
        };
        let read = self.view.as_deref().is_some_and(told);
        let desks = &mut self.desks.0;
        let shelved = desks
            .iter()
            .position(|(_, desk)| desk.messages.iter().any(sent));
        let messages = match (shelved, &mut self.view) {
            (Some(index), _) => &mut desks[index].1.messages,
            (None, Some(view)) => &mut view.messages,
            (None, None) => return false,
        };
        let Some(index) = messages.iter().position(sent) else {
            return false;
        };
        match status {
            ActionStatus::Requested => {
                messages[index].id = id.map(str::to_owned);
                if read && shelved.is_none() {
                    messages.remove(index);
                }
            }
            ActionStatus::Uncertain => {
                messages[index].uncertain = true;
                messages[index].label.insert_str(0, UNCERTAIN);
                let text = messages[index].text.clone();
                let read = |view: &mut Box<AgentView>| {
                    let same = |read: &EarlyRead| read.live.as_ref() == Some(&text);
                    let index = view.early.iter().position(same)?;
                    Some(view.early.remove(index))
                };
                if shelved.is_none() && self.view.as_mut().and_then(read).is_some() {
                    // The log showed it already.
                    self.view
                        .iter_mut()
                        .for_each(|view| view.messages.retain(|message| !sent(message)));
                    return true;
                }
                self.notify(safe_text(reason), Tone::Warning);
            }
            ActionStatus::Unsupported | ActionStatus::Failed => {
                let message = messages.remove(index);
                let place = match shelved {
                    Some(desk) => put_back(&mut self.desks.0[desk].1.draft, &message.draft)
                        .then_some("text is back in that subagent's prompt"),
                    None => self.on_agent_page(|app| {
                        (app.browsing.is_none() && put_back(&mut app.draft, &message.draft))
                            .then_some("text is back in the prompt")
                    }),
                };
                let place = place.unwrap_or("text kept in history (Ctrl+R)");
                self.notify(
                    format!("Not sent: {} · {place}", safe_text(reason)),
                    Tone::Error,
                );
            }
        }
        true
    }

    pub(super) fn note_stepped_in(&mut self, child_run: &str) {
        let run = |view: &AgentView| {
            (self.work.run_of(&view.target.child_id)).is_some_and(|run| run.run_id == child_run)
        };
        if self.view.as_deref().is_some_and(run)
            && let Some(view) = &mut self.view
        {
            view.stepped_in = true;
        }
    }

    pub(super) fn conversation_changed(
        &mut self,
        child_id: &str,
        update: ConversationUpdate,
        now: Instant,
    ) {
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.target.child_id == child_id)
        {
            self.on_agent_page(|app| {
                app.apply_conversation(update, now);
                app.sync_tool_inspector();
            });
        }
    }

    fn apply_conversation(&mut self, update: ConversationUpdate, now: Instant) {
        match update {
            ConversationUpdate::Opened {
                steps,
                truncated,
                inherited,
                running,
                unfinished,
            } => {
                self.cancel_transcript_selection();
                self.clear_live();
                self.transcript.clear();
                if let Some(view) = &mut self.view {
                    // The log says what arrived, better than a lost answer.
                    view.messages.retain(|message| !message.uncertain);
                    let heading = Cell::Subagent(safe_text(&view.target.name));
                    self.push(heading);
                }
                if inherited {
                    self.push(Cell::Notice(
                        "This subagent started with a copy of its parent's conversation, which is not repeated here.".into(),
                    ));
                }
                if truncated {
                    self.push(Cell::Notice("Earlier messages are not shown.".into()));
                }
                self.follow_steps(steps, None);
                // The turn may have started before the first event shown.
                self.agent_turn(running);
                if let Some((reasoning, text)) = unfinished {
                    self.stream(Stream::Start, now);
                    self.stream(Stream::Reasoning(reasoning), now);
                    self.stream(Stream::Text(text), now);
                }
                self.seen = self.transcript.arrivals();
                self.viewport.follow_tail();
            }
            ConversationUpdate::Steps(steps) => {
                let used = |step: &Step| matches!(step, Step::Committed | Step::TurnEnded(_));
                let used = steps.iter().any(used);
                self.follow_steps(steps, Some(now));
                if used {
                    self.read_agent_meters();
                }
            }
            ConversationUpdate::Stream(stream) => self.stream(stream, now),
            ConversationUpdate::Failed(reason) => {
                self.clear_live();
                if let Some(view) = &mut self.view {
                    view.status = Status::Failed(safe_text_owned(reason));
                }
            }
        }
    }

    fn agent_turn(&mut self, running: bool) {
        self.transcript.set_live(running);
        if let Some(view) = &mut self.view {
            view.status = if running {
                Status::Running
            } else {
                Status::Idle
            };
        }
    }

    /// Adds committed steps; `now` when they happen as it is watched.
    fn follow_steps(&mut self, steps: Vec<Step>, now: Option<Instant>) {
        // A thought opened while it streamed stays open.
        let mut expanded = false;
        for step in steps {
            match step {
                Step::Prompt { id, from, text } => {
                    self.agent_was_told(id.as_deref(), from, text, now.is_some());
                }
                Step::TurnStarted => {
                    self.transcript.begin_turn();
                    self.agent_turn(true);
                }
                Step::TurnEnded(problem) => {
                    self.clear_live();
                    self.agent_turn(false);
                    if let Some(problem) = problem {
                        self.push(Cell::Error(safe_text_owned(problem)));
                    }
                    if now.is_some() {
                        self.note_agent_reported();
                    }
                }
                Step::Committed => {
                    expanded = self.live_thought_expanded && self.live.is_some();
                    self.clear_live();
                }
                Step::Entry(Entry::Reply(text)) => {
                    if !text.trim().is_empty() {
                        self.push(Cell::Assistant(safe_text_owned(text)));
                    }
                }
                Step::Entry(Entry::Reasoning(mut thought)) => {
                    if !thought.text.trim().is_empty() {
                        thought.text = safe_text_owned(thought.text);
                        self.push(Cell::Thinking(thought));
                        if let Some(cell) = self.transcript.last_id().filter(|_| expanded) {
                            self.transcript.expand(cell);
                        }
                    }
                }
                Step::Entry(Entry::ToolCall {
                    id,
                    name,
                    arguments,
                }) => {
                    self.push(Cell::tool_call(id, name, arguments));
                    if let Some(now) = now {
                        self.transcript.start_call(now);
                    }
                }
                Step::Entry(Entry::ToolResult {
                    id,
                    output,
                    error,
                    diffs,
                }) => self.tool_finished(id, output, error, diffs),
            }
        }
    }

    /// It read a prompt. In the log so far (not `live`) only the id tells
    /// which: an earlier prompt may have had the same text.
    fn agent_was_told(&mut self, id: Option<&str>, from: Option<String>, text: String, live: bool) {
        // What another agent wrote is none of the user's messages.
        if from.is_none()
            && let Some(view) = &mut self.view
        {
            let messages = &mut view.messages;
            // It may read a message before the answer that names it arrives.
            // Only a message that will never get an id goes by its text.
            let read = messages
                .iter()
                .position(|message| id.is_some() && message.id.as_deref() == id)
                .or_else(|| {
                    messages
                        .iter()
                        .position(|message| live && message.uncertain && message.text == text)
                });
            if let Some(index) = read {
                messages.remove(index);
            } else if messages.iter().any(|message| message.id.is_none()) {
                view.early.push(EarlyRead {
                    id: id.map(str::to_owned),
                    live: live.then(|| text.clone()),
                });
            }
        }
        if !text.trim().is_empty() {
            let text = safe_text_owned(text);
            self.push(match from {
                Some(from) => Cell::Told {
                    from: crate::display::single_line(&from),
                    text,
                },
                None => Cell::User(text),
            });
        }
    }

    /// Harness reports the end of a subagent's turn to its parent, which
    /// usually takes it up: the user who stepped in should expect that.
    fn note_agent_reported(&mut self) {
        let Some(view) = &mut self.view else {
            return;
        };
        if std::mem::take(&mut view.stepped_in) {
            let name = safe_text(&view.target.name);
            self.notify(
                format!("{name} finished · Harness tells the agent that started it"),
                Tone::Info,
            );
        }
    }
}

impl Desks {
    fn take(&mut self, child_id: &str) -> Desk {
        match self.0.iter().position(|(id, _)| id == child_id) {
            Some(index) => self.0.remove(index).1,
            None => Desk::default(),
        }
    }

    fn put(&mut self, child_id: String, desk: Desk) {
        if !desk.draft.is_empty() || !desk.messages.is_empty() {
            self.0.push((child_id, desk));
        }
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
