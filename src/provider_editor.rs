//! The `/providers` editor for one custom (hand-declared) provider.
//!
//! Transient presentation state only: a draft over the Harness projection the
//! bridge returned, focus and the request ids it is waiting for. Harness owns
//! validation, persistence, credentials and discovery; every write carries the
//! revision the draft was loaded at and only the fields the person changed.
use crate::{
    app::Tone,
    composer::Composer,
    custom_wire::{
        Change, Confirmation, Credential, CustomCall, CustomCaps, CustomError, CustomModel,
        CustomReply, CustomRoute, DiscoverOutcome, DiscoverRequest, ModelEdit, ModelPatch,
        Reasoning, SaveOutcome, SaveRequest,
    },
    picker::{Choice, Item, Picker},
    transport::Secret,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::atomic::{AtomicU64, Ordering};

mod render;

/// Request ids are unique across editor instances, so a late reply for a
/// closed editor can never match a newer one.
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

fn next_request() -> u64 {
    NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
}

/// What the app should do after a key or a reply.
#[derive(Debug, PartialEq)]
pub enum Step {
    Stay,
    Close,
    /// Send these calls; each reply comes back through [`ProviderEditor::apply`].
    Send(Vec<(u64, CustomCall)>),
    /// Send these best-effort cancellations, then close.
    CloseAfter(Vec<(u64, CustomCall)>),
    /// Harness acknowledged a change; close, refresh and report.
    Done(Outcome),
}

#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub message: String,
    /// `provider/model` routes Harness no longer serves after this change.
    pub removed_routes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pending {
    Describe,
    Save,
    Remove,
    ClearKey,
}

#[derive(Debug, PartialEq)]
enum Phase {
    Loading,
    Ready,
    /// Harness could not be read; nothing can be saved.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum KeyChoice {
    /// Keep whatever the route names now (edit only).
    Keep,
    /// No credential reference.
    None,
    /// Type a replacement.
    Typed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    Id,
    Name,
    Url,
    Protocol,
    Key,
    Model(usize),
    AddModel,
    Fetch,
    DeleteKey,
    Remove,
    Cancel,
    Save,
}

struct DraftModel {
    /// The configured id this row edits, `None` for an added model.
    from: Option<String>,
    model: CustomModel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ModelRow {
    Id,
    Name,
    Context,
    MaxTokens,
    Input,
    Reasoning,
    Remove,
    Done,
}

const MODEL_ROWS: [ModelRow; 7] = [
    ModelRow::Id,
    ModelRow::Name,
    ModelRow::Context,
    ModelRow::MaxTokens,
    ModelRow::Input,
    ModelRow::Reasoning,
    ModelRow::Done,
];

const EDIT_MODEL_ROWS: [ModelRow; 8] = [
    ModelRow::Id,
    ModelRow::Name,
    ModelRow::Context,
    ModelRow::MaxTokens,
    ModelRow::Input,
    ModelRow::Reasoning,
    ModelRow::Remove,
    ModelRow::Done,
];

/// Added models cannot be removed before they are in the draft.
fn model_rows(index: Option<usize>) -> &'static [ModelRow] {
    if index.is_some() {
        &EDIT_MODEL_ROWS
    } else {
        &MODEL_ROWS
    }
}

impl ModelRow {
    /// Position in `ModelForm::fields`; action rows have no text field.
    fn field(self) -> Option<usize> {
        match self {
            Self::Id => Some(0),
            Self::Name => Some(1),
            Self::Context => Some(2),
            Self::MaxTokens => Some(3),
            Self::Input => Some(4),
            Self::Reasoning => Some(5),
            Self::Remove | Self::Done => None,
        }
    }
}

struct ModelForm {
    /// Row being edited, `None` while adding.
    index: Option<usize>,
    focus: usize,
    fields: [Composer; 6],
    error: Option<String>,
    /// Concise result of the last reasoning selection.
    notice: Option<String>,
    /// Open reasoning chooser; it edits a working copy until confirmed.
    reasoning: Option<ReasoningPicker>,
}

/// A transient multi-select over the schema-advertised reasoning levels.
/// Inherit and Disabled stay explicit choices of their own.
struct ReasoningPicker {
    picker: Picker,
    state: Reasoning,
    /// `(level, advertised by this Harness)`, including existing unlisted
    /// levels so opening and closing the selector never drops data.
    levels: Vec<(String, bool)>,
    /// Wire meaning remembered for levels removed during this picker session,
    /// so deselecting and reselecting restores custom and null mappings.
    remembered: Vec<(String, Option<String>)>,
}

enum ReasoningStep {
    Stay,
    Cancel,
    Done,
}

struct Discover {
    picker: Picker,
    candidates: Vec<CustomModel>,
    chosen: Vec<bool>,
    /// Whether discovery returned each candidate from the existing draft.
    returned: Vec<bool>,
    /// Maintained counters keep a single toggle O(1) over the fetched set.
    selected: usize,
    additions: usize,
    removals: usize,
    truncated: bool,
    total: u64,
}

enum Ask {
    Discard,
    Remove,
    DeleteKey {
        reference: String,
    },
    /// Harness asked before a save or discovery.
    Harness {
        confirm: Box<Confirmation>,
        discover: bool,
    },
}

pub struct ProviderEditor {
    create: bool,
    phase: Phase,
    caps: CustomCaps,
    /// The authoritative projection the draft was loaded from (edit).
    base: Option<CustomRoute>,
    id: Composer,
    name: Composer,
    url: Composer,
    protocol: usize,
    key_choice: KeyChoice,
    key: Composer,
    models: Vec<DraftModel>,
    /// Models removed or edited away from the loaded list.
    models_touched: bool,
    focus: usize,
    form: Option<ModelForm>,
    discover: Option<Discover>,
    ask: Option<(Ask, bool)>,
    pending: Option<(u64, Pending)>,
    discovery: Option<(u64, u64)>,
    generation: u64,
    /// A write may have reached Harness without an answer: reload first.
    unconfirmed: bool,
    /// Settings were written but the key was not; the next save retries it.
    key_retry: bool,
    status: Option<(String, Tone)>,
    /// Why the app forbids writes right now (busy turn, stale data…).
    gate: Option<String>,
}

impl ProviderEditor {
    /// Opens an editor; the returned step asks Harness for its data.
    pub fn open(provider: Option<&str>) -> (Self, Step) {
        let mut editor = Self {
            create: provider.is_none(),
            phase: Phase::Loading,
            caps: CustomCaps::default(),
            base: None,
            id: Composer::default(),
            name: Composer::default(),
            url: Composer::default(),
            protocol: 0,
            key_choice: if provider.is_none() {
                KeyChoice::None
            } else {
                KeyChoice::Keep
            },
            key: Composer::default(),
            models: Vec::new(),
            models_touched: false,
            focus: 0,
            form: None,
            discover: None,
            ask: None,
            pending: None,
            discovery: None,
            generation: 0,
            unconfirmed: false,
            key_retry: false,
            status: None,
            gate: None,
        };
        if let Some(provider) = provider {
            editor.id.set(provider);
        }
        let step = editor.describe();
        (editor, step)
    }

    pub fn set_gate(&mut self, gate: Option<String>) {
        self.gate = gate;
    }

    /// The discovery picker owns Ctrl+D for its bulk selection.
    pub fn claims_ctrl_d(&self) -> bool {
        self.discover.is_some()
    }

    /// The editor is going away without its own close: retire discovery and
    /// hand back a write still waiting for Harness, whose reply the app reports.
    pub fn abandon(&mut self) -> (Vec<(u64, CustomCall)>, Option<u64>) {
        self.key.clear();
        let pending = self
            .pending
            .take()
            .filter(|(_, kind)| *kind != Pending::Describe)
            .map(|(id, _)| id);
        (self.retire_discovery(), pending)
    }

    fn describe(&mut self) -> Step {
        let id = next_request();
        self.pending = Some((id, Pending::Describe));
        let provider = (!self.create).then(|| self.id.text().to_owned());
        Step::Send(vec![(id, CustomCall::Describe { provider })])
    }

    fn load(&mut self, caps: CustomCaps) {
        let route = caps.route.clone();
        self.caps = caps;
        self.phase = Phase::Ready;
        self.unconfirmed = false;
        self.key_retry = false;
        self.models_touched = false;
        self.form = None;
        self.key.clear();
        match route {
            Some(route) => {
                self.name.set(route.display_name.as_deref().unwrap_or(""));
                self.url.set(route.base_url.as_deref().unwrap_or(""));
                self.protocol = route
                    .api
                    .as_ref()
                    .and_then(|api| self.caps.protocols.iter().position(|p| p == api))
                    .unwrap_or(0);
                self.key_choice = KeyChoice::Keep;
                self.models = route
                    .models
                    .iter()
                    .map(|model| DraftModel {
                        from: Some(model.id.clone()),
                        model: model.clone(),
                    })
                    .collect();
                self.base = Some(route);
            }
            None => self.base = None,
        }
        self.focus = self.focus.min(self.rows().len().saturating_sub(1));
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if self.create {
            rows.push(Row::Id);
        }
        rows.extend([Row::Name, Row::Url, Row::Protocol, Row::Key]);
        rows.extend((0..self.models.len()).map(Row::Model));
        rows.extend([Row::AddModel, Row::Fetch]);
        if let Some(base) = &self.base {
            if base.key.as_ref().is_some_and(|key| key.configured) && base.key_ref.is_some() {
                rows.push(Row::DeleteKey);
            }
            if !base.inherited {
                rows.push(Row::Remove);
            }
        }
        rows.extend([Row::Cancel, Row::Save]);
        rows
    }

    fn focused(&self) -> Row {
        let rows = self.rows();
        rows[self.focus.min(rows.len() - 1)]
    }

    /// Key options in cycling order, the route's default first.
    fn key_choices(&self) -> &'static [KeyChoice] {
        match &self.base {
            // Harness would write an inherited reference straight back.
            Some(base) if base.key_ref.is_some() && base.key_ref_inherited => {
                &[KeyChoice::Keep, KeyChoice::Typed]
            }
            Some(base) if base.key_ref.is_some() => {
                &[KeyChoice::Keep, KeyChoice::Typed, KeyChoice::None]
            }
            _ => &[KeyChoice::None, KeyChoice::Typed],
        }
    }

    fn api(&self) -> Option<&str> {
        self.caps.protocols.get(self.protocol).map(String::as_str)
    }

    fn typed_key(&self) -> Option<Secret> {
        (self.key_choice == KeyChoice::Typed && !self.key.text().trim().is_empty())
            .then(|| Secret::new(self.key.text().trim().to_owned()))
    }

    fn model_edits(&self) -> Option<Vec<ModelEdit>> {
        let base = self
            .base
            .as_ref()
            .map_or(&[][..], |route| &route.models[..]);
        let edits: Vec<_> = self
            .models
            .iter()
            .map(|draft| {
                let original = draft
                    .from
                    .as_ref()
                    .and_then(|from| base.iter().find(|model| &model.id == from));
                ModelEdit {
                    from: draft.from.clone(),
                    id: draft.model.id.clone(),
                    patch: patch(original, &draft.model),
                }
            })
            .collect();
        let unchanged = !self.models_touched
            && edits.len() == base.len()
            && edits.iter().zip(base).all(|(edit, model)| {
                edit.from.as_deref() == Some(model.id.as_str())
                    && edit.id == model.id
                    && edit.patch.is_empty()
            });
        (!unchanged).then_some(edits)
    }

    fn field_change(current: &str, base: Option<&str>) -> Change<String> {
        let current = current.trim();
        if current == base.unwrap_or("") {
            None
        } else if current.is_empty() {
            Some(None)
        } else {
            Some(Some(current.to_owned()))
        }
    }

    fn save_request(&self, confirmed: Option<Confirmation>) -> SaveRequest {
        let base = self.base.as_ref();
        let credential = match self.key_choice {
            _ if confirmed
                .as_ref()
                .is_some_and(|confirm| confirm.reuse.is_some()) =>
            {
                Credential::Ref
            }
            KeyChoice::None => Credential::None,
            KeyChoice::Keep | KeyChoice::Typed => Credential::Keep,
        };
        let api_base = base.and_then(|route| route.api.as_deref());
        SaveRequest {
            create: self.create,
            provider: self.id.text().trim().to_owned(),
            revision: self.caps.revision,
            display_name: Self::field_change(
                self.name.text(),
                base.and_then(|route| route.display_name.as_deref()),
            ),
            base_url: Self::field_change(
                self.url.text(),
                base.and_then(|route| route.base_url.as_deref()),
            ),
            api: match self.api() {
                Some(api) if Some(api) != api_base => Some(Some(api.to_owned())),
                _ => None,
            },
            models: if self.create {
                Some(self.model_edits().unwrap_or_default())
            } else {
                self.model_edits()
            },
            key: self.typed_key(),
            credential,
            expect_ref: base.map(|route| route.key_ref.clone()),
            confirmed,
        }
    }

    /// Whether anything differs from what was loaded.
    pub fn dirty(&self) -> bool {
        if self.phase != Phase::Ready {
            return false;
        }
        if self.create {
            return !self.id.text().trim().is_empty()
                || !self.name.text().trim().is_empty()
                || !self.url.text().trim().is_empty()
                || !self.models.is_empty()
                || self.typed_key().is_some();
        }
        let request = self.save_request(None);
        request.display_name.is_some()
            || request.base_url.is_some()
            || request.api.is_some()
            || request.models.is_some()
            || request.key.is_some()
            || self.key_choice == KeyChoice::None
    }

    fn write_blocked(&self) -> Option<String> {
        if let Some((_, pending)) = self.pending {
            return Some(match pending {
                Pending::Describe => "Loading from Harness…".into(),
                _ => "Waiting for Harness to answer…".into(),
            });
        }
        match &self.phase {
            Phase::Loading => return Some("Loading from Harness…".into()),
            Phase::Failed(reason) => return Some(reason.clone()),
            Phase::Ready => {}
        }
        if !self.caps.capable {
            return Some(
                self.caps
                    .reason
                    .clone()
                    .unwrap_or_else(|| "Harness cannot edit custom providers here".into()),
            );
        }
        if self.unconfirmed {
            return Some("The last change was not confirmed · F5 reloads before saving".into());
        }
        self.gate.clone()
    }

    fn save(&mut self, confirmed: Option<Confirmation>) -> Step {
        if let Some(reason) = self.write_blocked() {
            return self.say(reason, Tone::Warning);
        }
        let request = self.save_request(confirmed);
        if request.provider.is_empty() {
            return self.say("Enter a provider ID".into(), Tone::Warning);
        }
        if !self.create && !self.dirty() && !self.key_retry {
            return self.say("Nothing to save".into(), Tone::Info);
        }
        if self.key_choice == KeyChoice::Typed && request.key.is_none() {
            return self.say(
                "Type the API key, or choose another key option".into(),
                Tone::Warning,
            );
        }
        let id = next_request();
        self.pending = Some((id, Pending::Save));
        self.status = Some(("Saving through Harness…".into(), Tone::Info));
        Step::Send(vec![(id, CustomCall::Save(Box::new(request)))])
    }

    fn say(&mut self, text: String, tone: Tone) -> Step {
        self.status = Some((text, tone));
        Step::Stay
    }

    /// Any change to what discovery would ask about retires the running one.
    fn retire_discovery(&mut self) -> Vec<(u64, CustomCall)> {
        self.generation += 1;
        self.discover = None;
        match self.discovery.take() {
            Some((_, generation)) => vec![(next_request(), CustomCall::Cancel { generation })],
            None => Vec::new(),
        }
    }

    fn fetch(&mut self, confirmed: Option<Confirmation>) -> Step {
        if self.phase != Phase::Ready || !self.caps.capable || !self.caps.discovery {
            return self.say(
                "Harness offers no model discovery here".into(),
                Tone::Warning,
            );
        }
        let url = self.url.text().trim().to_owned();
        if url.is_empty() {
            return self.say("Enter the base URL first".into(), Tone::Warning);
        }
        let mut calls = self.retire_discovery();
        let id = next_request();
        let generation = self.generation;
        self.discovery = Some((id, generation));
        self.status = Some(("Fetching available models…".into(), Tone::Info));
        calls.push((
            id,
            CustomCall::Discover(Box::new(DiscoverRequest {
                generation,
                provider: (!self.create).then(|| self.id.text().to_owned()),
                use_saved: (!self.create && self.key_choice != KeyChoice::None)
                    || confirmed.is_some(),
                base_url: url,
                api: self.api().map(str::to_owned),
                key: self.typed_key(),
                confirmed,
            })),
        ));
        Step::Send(calls)
    }

    /// Remove one model from the transient draft. Shared by the focused-row
    /// shortcut and the model form's explicit action; never persists.
    fn remove_model(&mut self, index: usize) {
        if index >= self.models.len() {
            return;
        }
        self.models.remove(index);
        self.models_touched = true;
        self.form = None;
        self.focus = self.focus.min(self.rows().len().saturating_sub(1));
        self.status = Some(("Model removed · save to keep".into(), Tone::Info));
    }

    /// Closes the editor, retiring its discovery; refused while a write is pending.
    fn close(&mut self) -> Step {
        if matches!(
            self.pending,
            Some((_, Pending::Save | Pending::Remove | Pending::ClearKey))
        ) {
            return self.say(
                "Waiting for Harness to answer before closing…".into(),
                Tone::Warning,
            );
        }
        let calls = self.retire_discovery();
        self.key.clear();
        if calls.is_empty() {
            Step::Close
        } else {
            Step::CloseAfter(calls)
        }
    }

    pub fn paste(&mut self, text: &str) {
        let text = text.replace(['\r', '\n'], "");
        if let Some(discover) = &mut self.discover {
            discover.picker.paste(&text);
            discover.refresh_hint();
            return;
        }
        if let Some(form) = &mut self.form {
            if let Some(reasoning) = &mut form.reasoning {
                reasoning.picker.paste(&text);
            } else if let Some(field) = form.fields.get_mut(form.focus) {
                field.paste(&text);
            }
            return;
        }
        let row = self.focused();
        if let Some(field) = self.text_field(row) {
            field.paste(text.trim());
            if matches!(row, Row::Url | Row::Key) {
                self.generation += 1;
            }
        }
    }

    fn text_field(&mut self, row: Row) -> Option<&mut Composer> {
        match row {
            Row::Id if self.create => Some(&mut self.id),
            Row::Name => Some(&mut self.name),
            Row::Url => Some(&mut self.url),
            Row::Key if self.key_choice == KeyChoice::Typed => Some(&mut self.key),
            _ => None,
        }
    }

    /// The picker in front, if the editor is showing one.
    pub fn list(&mut self) -> Option<&mut Picker> {
        if self.ask.is_some() {
            return None;
        }
        if let Some(discover) = &mut self.discover {
            return Some(&mut discover.picker);
        }
        let reasoning = self.form.as_mut()?.reasoning.as_mut()?;
        Some(&mut reasoning.picker)
    }

    /// Focuses clicked row `index` of what is shown. True when Enter should
    /// act on it; a text field is only focused.
    pub fn select_row(&mut self, index: usize) -> bool {
        if let Some((_, yes)) = &mut self.ask {
            *yes = index == 1;
            return true;
        }
        if let Some(form) = &mut self.form {
            form.focus = index;
            return matches!(
                model_rows(form.index)[index],
                ModelRow::Reasoning | ModelRow::Remove | ModelRow::Done
            );
        }
        self.focus = index;
        match self.focused() {
            Row::Id | Row::Name | Row::Url => false,
            Row::Key => self.key_choice != KeyChoice::Typed,
            _ => true,
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Step {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.ask.is_some() {
            return self.ask_key(key);
        }
        if self.discover.is_some() {
            return self.discover_key(key);
        }
        if self.form.is_some() {
            return self.form_key(key);
        }
        if key.code == KeyCode::F(5) {
            if self.pending.is_some() {
                return Step::Stay;
            }
            self.status = None;
            return self.describe();
        }
        if ctrl && key.code == KeyCode::Char('s') {
            return self.save(None);
        }
        if key.code == KeyCode::Esc {
            if self.dirty() {
                self.ask = Some((Ask::Discard, false));
                return Step::Stay;
            }
            return self.close();
        }
        let rows = self.rows();
        let row = self.focused();
        match key.code {
            KeyCode::Tab | KeyCode::Down => {
                self.focus = (self.focus + 1) % rows.len();
                return Step::Stay;
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.focus = (self.focus + rows.len() - 1) % rows.len();
                return Step::Stay;
            }
            _ => {}
        }
        match (row, key.code) {
            // The two footer buttons share one row, so left/right follows it.
            // Outward arrows are no-ops and this only moves focus.
            (Row::Cancel, KeyCode::Right) => {
                self.focus = rows
                    .iter()
                    .position(|row| *row == Row::Save)
                    .unwrap_or(self.focus);
                return Step::Stay;
            }
            (Row::Save, KeyCode::Left) => {
                self.focus = rows
                    .iter()
                    .position(|row| *row == Row::Cancel)
                    .unwrap_or(self.focus);
                return Step::Stay;
            }
            (
                Row::Protocol,
                KeyCode::Left | KeyCode::Right | KeyCode::Enter | KeyCode::Char(' '),
            ) => {
                let count = self.caps.protocols.len().max(1);
                self.protocol = if key.code == KeyCode::Left {
                    (self.protocol + count - 1) % count
                } else {
                    (self.protocol + 1) % count
                };
                return Step::Send(self.retire_discovery()).or_stay();
            }
            (Row::Key, KeyCode::Left | KeyCode::Right | KeyCode::Enter)
                if self.key_choice != KeyChoice::Typed =>
            {
                let choices = self.key_choices();
                let at = choices
                    .iter()
                    .position(|c| *c == self.key_choice)
                    .unwrap_or(0);
                let next = if key.code == KeyCode::Left {
                    (at + choices.len() - 1) % choices.len()
                } else {
                    (at + 1) % choices.len()
                };
                self.key_choice = choices[next];
                self.key.clear();
                return Step::Send(self.retire_discovery()).or_stay();
            }
            (Row::Key, KeyCode::Backspace) if self.key.is_empty() => {
                // Leave typing: back to the route's default choice.
                self.key_choice = self.key_choices()[0];
                return Step::Send(self.retire_discovery()).or_stay();
            }
            (Row::Model(index), KeyCode::Enter) => {
                self.form = Some(ModelForm::edit(Some(index), &self.models[index].model));
                return Step::Stay;
            }
            (Row::Model(index), KeyCode::Delete | KeyCode::Backspace) => {
                self.remove_model(index);
                return Step::Stay;
            }
            (Row::AddModel, KeyCode::Enter) => {
                self.form = Some(ModelForm::edit(None, &CustomModel::default()));
                return Step::Stay;
            }
            (Row::Fetch, KeyCode::Enter) => return self.fetch(None),
            (Row::DeleteKey, KeyCode::Enter) => {
                if let Some(reference) = self.base.as_ref().and_then(|b| b.key_ref.clone()) {
                    self.ask = Some((Ask::DeleteKey { reference }, false));
                }
                return Step::Stay;
            }
            (Row::Remove, KeyCode::Enter) => {
                self.ask = Some((Ask::Remove, false));
                return Step::Stay;
            }
            (Row::Cancel, KeyCode::Enter) => {
                if self.dirty() {
                    self.ask = Some((Ask::Discard, false));
                    return Step::Stay;
                }
                return self.close();
            }
            (Row::Save, KeyCode::Enter) => return self.save(None),
            (_, KeyCode::Enter) => {
                self.focus = (self.focus + 1) % rows.len();
                return Step::Stay;
            }
            _ => {}
        }
        let moves_endpoint = matches!(row, Row::Url | Row::Key);
        let Some(field) = self.text_field(row) else {
            return Step::Stay;
        };
        if !edit(field, key) {
            return Step::Stay;
        }
        if moves_endpoint {
            return Step::Send(self.retire_discovery()).or_stay();
        }
        Step::Stay
    }

    fn form_key(&mut self, key: KeyEvent) -> Step {
        if self
            .form
            .as_ref()
            .is_some_and(|form| form.reasoning.is_some())
        {
            return self.reasoning_key(key);
        }
        let levels = self.caps.levels.clone();
        let modalities = self.caps.modalities.clone();
        let form = self.form.as_mut().expect("form is open");
        let rows = model_rows(form.index);
        let row = rows[form.focus];
        match key.code {
            KeyCode::Esc => {
                self.form = None;
                return Step::Stay;
            }
            KeyCode::Tab | KeyCode::Down => form.focus = (form.focus + 1) % rows.len(),
            KeyCode::BackTab | KeyCode::Up => {
                form.focus = (form.focus + rows.len() - 1) % rows.len()
            }
            // Remove and Done share one row in edit mode.
            KeyCode::Left if form.index.is_some() && row == ModelRow::Done => {
                form.focus = rows
                    .iter()
                    .position(|row| *row == ModelRow::Remove)
                    .expect("edit rows offer Remove");
            }
            KeyCode::Right if form.index.is_some() && row == ModelRow::Remove => {
                form.focus = rows
                    .iter()
                    .position(|row| *row == ModelRow::Done)
                    .expect("edit rows offer Done");
            }
            KeyCode::Enter if row == ModelRow::Reasoning => {
                form.open_reasoning(&levels);
            }
            KeyCode::Enter if row == ModelRow::Remove => {
                let index = form.index.expect("Remove is edit-only");
                self.form = None;
                self.remove_model(index);
                return Step::Stay;
            }
            KeyCode::Enter if row != ModelRow::Done => form.focus = (form.focus + 1) % rows.len(),
            KeyCode::Enter => {
                let index = form.index;
                let original = index.map(|index| &self.models[index].model);
                match form.model(original, &levels, &modalities) {
                    Err(error) => form.error = Some(error),
                    Ok(model) => {
                        let duplicate = self
                            .models
                            .iter()
                            .enumerate()
                            .any(|(at, draft)| Some(at) != index && draft.model.id == model.id);
                        if duplicate {
                            form.error = Some(format!("{} is already listed", model.id));
                            return Step::Stay;
                        }
                        match index {
                            Some(index) => self.models[index].model = model,
                            None => self.models.push(DraftModel { from: None, model }),
                        }
                        self.models_touched = true;
                        self.form = None;
                    }
                }
            }
            _ => {
                if let Some(field) = row.field().and_then(|index| form.fields.get_mut(index))
                    && edit(field, key)
                {
                    form.error = None;
                    form.notice = None;
                }
            }
        }
        Step::Stay
    }

    fn reasoning_key(&mut self, key: KeyEvent) -> Step {
        let form = self.form.as_mut().expect("form is open");
        let action = form.reasoning.as_mut().expect("reasoning is open").key(key);
        match action {
            ReasoningStep::Stay => {}
            ReasoningStep::Cancel => form.reasoning = None,
            ReasoningStep::Done => {
                let reasoning = form.reasoning.take().expect("reasoning is open");
                form.fields[5].set(&reasoning_text(&reasoning.state));
                form.notice = Some(reasoning_summary(&reasoning.state));
                form.error = None;
            }
        }
        Step::Stay
    }

    fn discover_key(&mut self, key: KeyEvent) -> Step {
        if key.code == KeyCode::Esc {
            self.discover = None;
            return Step::Stay;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            let discover = self.discover.take().expect("discovery is open");
            self.adopt(discover);
            return Step::Stay;
        }
        let discover = self.discover.as_mut().expect("discovery is open");
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('d' | 'D'))
        {
            discover.toggle_matches();
            discover.refresh_hint();
            return Step::Stay;
        }
        if let Choice::Chose(value) = discover.picker.key(key)
            && let Ok(index) = value.parse::<usize>()
        {
            discover.toggle(index);
        }
        // The bulk shortcut is labelled for the current filter scope.
        discover.refresh_hint();
        Step::Stay
    }

    /// Adopt chosen candidates into the draft; existing settings stay, models
    /// the endpoint did not list stay, nothing is persisted.
    fn adopt(&mut self, discover: Discover) {
        let mut added = 0;
        let mut removed = 0;
        for (index, (candidate, chosen)) in
            discover.candidates.iter().zip(&discover.chosen).enumerate()
        {
            let present = self
                .models
                .iter()
                .position(|draft| draft.model.id == candidate.id);
            match (chosen, present) {
                (true, None) => {
                    self.models.push(DraftModel {
                        from: None,
                        model: CustomModel {
                            extra: Vec::new(),
                            reasoning: Reasoning::Inherit,
                            ..candidate.clone()
                        },
                    });
                    added += 1;
                }
                (false, Some(position)) if discover.returned[index] => {
                    self.models.remove(position);
                    removed += 1;
                }
                _ => {}
            }
        }
        if added + removed > 0 {
            self.models_touched = true;
        }
        self.status = Some((
            format!("{added} added · {removed} removed · save to keep"),
            Tone::Info,
        ));
    }

    fn ask_key(&mut self, key: KeyEvent) -> Step {
        let (_, yes) = self.ask.as_mut().expect("a question is open");
        match key.code {
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                *yes = !*yes;
                return Step::Stay;
            }
            KeyCode::Esc => {
                let (ask, _) = self.ask.take().expect("a question is open");
                return self.declined(ask);
            }
            KeyCode::Enter => {}
            _ => return Step::Stay,
        }
        let (ask, yes) = self.ask.take().expect("a question is open");
        if !yes {
            return self.declined(ask);
        }
        match ask {
            Ask::Discard => self.close(),
            Ask::Remove => {
                if let Some(reason) = self.write_blocked() {
                    return self.say(reason, Tone::Warning);
                }
                let id = next_request();
                self.pending = Some((id, Pending::Remove));
                Step::Send(vec![(
                    id,
                    CustomCall::Remove {
                        provider: self.id.text().to_owned(),
                        revision: self.caps.revision,
                    },
                )])
            }
            Ask::DeleteKey { reference } => {
                if let Some(reason) = self.write_blocked() {
                    return self.say(reason, Tone::Warning);
                }
                let id = next_request();
                self.pending = Some((id, Pending::ClearKey));
                Step::Send(vec![(
                    id,
                    CustomCall::ClearKey {
                        provider: self.id.text().to_owned(),
                        expect_ref: reference,
                        shared_with: self
                            .base
                            .as_ref()
                            .map(|base| base.shared_with.clone())
                            .unwrap_or_default(),
                    },
                )])
            }
            Ask::Harness {
                confirm,
                discover: true,
            } => self.fetch(Some(*confirm)),
            Ask::Harness {
                confirm,
                discover: false,
            } => self.save(Some(*confirm)),
        }
    }

    fn declined(&mut self, ask: Ask) -> Step {
        match ask {
            Ask::Harness { discover, .. } => self.say(
                if discover {
                    "Nothing was sent · type a key to fetch without saved credentials".into()
                } else {
                    "Not saved · nothing was sent".into()
                },
                Tone::Info,
            ),
            _ => Step::Stay,
        }
    }

    /// A bridge reply; anything not for this editor's pending ids is ignored.
    pub fn apply(&mut self, request_id: u64, result: Result<CustomReply, CustomError>) -> Step {
        if self.discovery.is_some_and(|(id, _)| id == request_id) {
            let (_, generation) = self.discovery.take().expect("checked");
            return self.discovered(generation, result);
        }
        let Some((id, pending)) = self.pending else {
            return Step::Stay;
        };
        if id != request_id {
            return Step::Stay;
        }
        self.pending = None;
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                if error.unconfirmed {
                    self.unconfirmed = true;
                    return self.say(
                        format!(
                            "{} · outcome unknown; F5 reloads before retrying",
                            error.message
                        ),
                        Tone::Error,
                    );
                }
                if pending == Pending::Describe {
                    self.phase = Phase::Failed(error.message.clone());
                }
                return self.say(error.message, Tone::Error);
            }
        };
        match reply {
            CustomReply::Described(caps) => {
                if !caps.capable {
                    self.caps = caps;
                    self.phase = Phase::Ready;
                    return Step::Stay;
                }
                self.load(caps);
                Step::Stay
            }
            CustomReply::Saved(SaveOutcome::Saved {
                removed_routes,
                settings_applied,
                ..
            }) => {
                self.key.clear();
                let provider = self.id.text().trim().to_owned();
                Step::Done(Outcome {
                    message: match (self.create, settings_applied) {
                        (true, _) => format!("{provider}: custom provider added"),
                        (false, true) => format!("{provider}: saved"),
                        (false, false) => format!("{provider}: key stored"),
                    },
                    removed_routes,
                })
            }
            CustomReply::Saved(SaveOutcome::Partial {
                revision,
                route,
                error,
                ..
            }) => {
                // Settings are written: continue as an edit of what Harness has now,
                // keeping the typed key for an explicit, identity-checked retry.
                let typed = self.key.text().to_owned();
                self.create = false;
                if let Some(route) = route {
                    let caps = CustomCaps {
                        revision,
                        route: Some(route),
                        ..self.caps.clone()
                    };
                    self.load(caps);
                }
                self.key_choice = KeyChoice::Typed;
                self.key.set(&typed);
                self.key_retry = true;
                self.focus = self.rows().iter().position(|row| *row == Row::Save).unwrap_or(0);
                self.say(
                    format!("Settings saved, but the key was not stored: {error} · Ctrl+S retries the key"),
                    Tone::Error,
                )
            }
            CustomReply::Saved(SaveOutcome::Conflict { revision }) => self.say(
                format!(
                    "Settings changed elsewhere (revision {revision}) · nothing saved · F5 reloads and discards this draft"
                ),
                Tone::Error,
            ),
            CustomReply::Saved(SaveOutcome::Confirm(confirm)) => {
                self.status = None;
                self.ask = Some((Ask::Harness { confirm, discover: false }, false));
                Step::Stay
            }
            CustomReply::Removed {
                removed_routes,
                key_ref,
                ..
            } => Step::Done(Outcome {
                message: match key_ref {
                    Some(reference) => format!(
                        "{}: provider removed · key {reference} kept",
                        self.id.text()
                    ),
                    None => format!("{}: provider removed", self.id.text()),
                },
                removed_routes,
            }),
            CustomReply::RemoveConflict { revision } => self.say(
                format!("Settings changed elsewhere (revision {revision}) · nothing removed · F5 reloads"),
                Tone::Error,
            ),
            CustomReply::KeyCleared(message) => {
                self.status = Some((message, Tone::Info));
                self.describe()
            }
            CustomReply::Discovered { .. } | CustomReply::CancelAccepted => Step::Stay,
        }
    }

    fn discovered(&mut self, generation: u64, result: Result<CustomReply, CustomError>) -> Step {
        if generation != self.generation {
            return Step::Stay;
        }
        let outcome = match result {
            Ok(CustomReply::Discovered { outcome, .. }) => outcome,
            Ok(_) => return Step::Stay,
            Err(error) => return self.say(format!("Fetch failed: {}", error.message), Tone::Error),
        };
        match outcome {
            DiscoverOutcome::Cancelled => self.say("Fetch cancelled".into(), Tone::Info),
            DiscoverOutcome::Confirm(confirm) => {
                self.status = None;
                self.ask = Some((
                    Ask::Harness {
                        confirm,
                        discover: true,
                    },
                    false,
                ));
                Step::Stay
            }
            DiscoverOutcome::Found {
                candidates,
                truncated,
                total,
            } => {
                if candidates.is_empty() {
                    return self.say(
                        "The endpoint listed no models · add them by hand".into(),
                        Tone::Info,
                    );
                }
                let returned: Vec<bool> = candidates
                    .iter()
                    .map(|candidate| {
                        self.models
                            .iter()
                            .any(|draft| draft.model.id == candidate.id)
                    })
                    .collect();
                let chosen = returned.clone();
                let selected = chosen.iter().filter(|chosen| **chosen).count();
                let mut discover = Discover {
                    picker: Picker::new(
                        "Available models",
                        "enter toggle · ctrl+d all · ctrl+s confirm · esc cancel",
                        "No models match",
                    )
                    .filter_hint("Filter models…")
                    // A fixed tick column means selecting the first candidate
                    // (or clearing the last) does not move the details.
                    .reserve_badge(),
                    candidates,
                    chosen,
                    returned,
                    selected,
                    additions: 0,
                    removals: 0,
                    truncated,
                    total,
                };
                let items = discover.items();
                discover.picker.set_items(items);
                discover.refresh_title();
                discover.refresh_hint();
                self.status = None;
                self.discover = Some(discover);
                Step::Stay
            }
        }
    }

    /// The bridge went away: nothing in flight can be confirmed any more.
    pub fn disconnect(&mut self) {
        if let Some((_, pending)) = self.pending.take() {
            if pending == Pending::Describe {
                self.phase = Phase::Failed("Harness bridge disconnected".into());
            } else {
                self.unconfirmed = true;
                self.status = Some((
                    "Harness bridge disconnected · outcome unknown; F5 reloads before retrying"
                        .into(),
                    Tone::Error,
                ));
            }
        }
        self.discovery = None;
        self.discover = None;
    }
}

impl Step {
    fn or_stay(self) -> Self {
        match self {
            Self::Send(calls) if calls.is_empty() => Self::Stay,
            step => step,
        }
    }
}

/// A selected-row tick. The picker draws the mark from the tone, so the
/// badge text stays empty and the row shows exactly one checkmark.
fn checked(on: bool) -> Option<(String, Tone)> {
    on.then(|| (String::new(), Tone::Info))
}

impl Discover {
    fn items(&self) -> Vec<Item> {
        self.candidates
            .iter()
            .enumerate()
            .map(|(index, model)| Item {
                search: String::new(),
                label: model.id.clone(),
                badge: checked(self.chosen[index]),
                detail: model_details(model),
                value: index.to_string(),
            })
            .collect()
    }

    /// Selection total, pending draft changes and the fetched-limit note.
    fn title(&self) -> String {
        // Keep the fetched-limit note inside an ordinary 44-column dialog:
        // the shorter heading leaves room for both counts.
        let heading = if self.truncated {
            "Models"
        } else {
            "Available models"
        };
        let mut title = format!(
            "{heading} · {}/{} selected",
            self.selected,
            self.candidates.len()
        );
        if self.truncated {
            title.push_str(&format!(
                " · {}/{} shown",
                self.candidates.len(),
                self.total
            ));
        }
        match (self.additions, self.removals) {
            (0, 0) => {}
            (added, 0) => title.push_str(&format!(" · +{added} pending")),
            (0, removed) => title.push_str(&format!(" · -{removed} pending")),
            (added, removed) => title.push_str(&format!(" · +{added}/-{removed} pending")),
        }
        title
    }

    fn refresh_title(&mut self) {
        self.picker.title = self.title();
    }

    /// The bulk shortcut always says whether it covers the whole fetched set
    /// or just the current filter.
    fn refresh_hint(&mut self) {
        let scope = if self.picker.query.text().is_empty() {
            "all"
        } else {
            "matches"
        };
        let mut hint = format!("enter toggle · ctrl+d {scope} · ctrl+s confirm · esc cancel");
        // Short fixed lists hide the search row, so say filtering exists.
        // Once it is shown (a longer list or a typed query) the row is enough.
        if self.candidates.len() <= 7 && self.picker.query.text().is_empty() {
            hint.push_str(" · type filter");
        }
        self.picker.hint = hint;
    }

    /// Flip one candidate and its badge. O(1) in the fetched set.
    fn set_chosen(&mut self, index: usize, on: bool) {
        if self.flip(index, on) {
            self.refresh_title();
        }
    }

    /// Update one choice without rebuilding anything; false when unchanged.
    fn flip(&mut self, index: usize, on: bool) -> bool {
        if self.chosen.get(index) == Some(&on) || index >= self.chosen.len() {
            return false;
        }
        self.chosen[index] = on;
        if on {
            self.selected += 1;
        } else {
            self.selected = self.selected.saturating_sub(1);
        }
        match (on, self.returned[index]) {
            (true, true) => self.removals = self.removals.saturating_sub(1),
            (true, false) => self.additions += 1,
            (false, true) => self.removals += 1,
            (false, false) => self.additions = self.additions.saturating_sub(1),
        }
        self.picker.items[index].badge = checked(on);
        true
    }

    fn toggle(&mut self, index: usize) {
        if let Some(on) = self.chosen.get(index).map(|on| !on) {
            self.set_chosen(index, on);
        }
    }

    /// Select every match, or clear every match when all are already chosen.
    /// Hidden nonmatches keep their choices; one pass and one title update.
    fn toggle_matches(&mut self) {
        let matching: Vec<usize> = self.picker.matching_indices().collect();
        let on = matching.iter().any(|index| !self.chosen[*index]);
        let mut changed = false;
        for index in matching {
            changed |= self.flip(index, on);
        }
        if changed {
            self.refresh_title();
        }
    }
}

impl ReasoningPicker {
    /// Opens on a working copy of the field. Existing level spellings and
    /// wire mappings survive even when the schema does not advertise them.
    fn open(text: &str, advertised: &[String]) -> Result<Self, String> {
        let state = match parse_reasoning(text, &[])? {
            Reasoning::Levels(levels) if levels.is_empty() => Reasoning::Inherit,
            state => state,
        };
        let mut levels: Vec<(String, bool)> = advertised
            .iter()
            .cloned()
            .map(|level| (level, true))
            .collect();
        let remembered = match &state {
            Reasoning::Levels(entries) => entries.clone(),
            Reasoning::Inherit | Reasoning::Off => Vec::new(),
        };
        if let Reasoning::Levels(entries) = &state {
            for (level, _) in entries {
                if !levels.iter().any(|(known, _)| known == level) {
                    levels.push((level.clone(), false));
                }
            }
        }
        let mut chooser = Self {
            picker: Picker::new(
                "Reasoning",
                "enter toggle · ctrl+s done · esc cancel",
                "No reasoning levels",
            )
            .filter_hint("Filter levels…"),
            state,
            levels,
            remembered,
        };
        chooser.refresh();
        Ok(chooser)
    }

    fn items(&self) -> Vec<Item> {
        let entries = match &self.state {
            Reasoning::Levels(entries) => entries.as_slice(),
            _ => &[],
        };
        let mut items = vec![
            Item {
                search: String::new(),
                label: "Inherit".into(),
                badge: checked(matches!(self.state, Reasoning::Inherit)),
                detail: "provider default".into(),
                value: "inherit".into(),
            },
            Item {
                search: String::new(),
                label: "Disabled".into(),
                badge: checked(matches!(self.state, Reasoning::Off)),
                detail: "no reasoning".into(),
                value: "disabled".into(),
            },
        ];
        for (level, advertised) in &self.levels {
            let wire = entries
                .iter()
                .find(|(known, _)| known == level)
                .map(|(_, wire)| wire.clone());
            let mut details = Vec::new();
            if !advertised {
                details.push("not advertised".to_owned());
            }
            match &wire {
                Some(Some(wire)) if wire != level => details.push(format!("wire: {wire}")),
                Some(None) => details.push("wire: none".into()),
                _ => {}
            }
            items.push(Item {
                search: String::new(),
                label: level.clone(),
                badge: checked(wire.is_some()),
                detail: details.join(" · "),
                value: format!("level:{level}"),
            });
        }
        items
    }

    fn refresh(&mut self) {
        self.picker.set_items(self.items());
    }

    fn key(&mut self, key: KeyEvent) -> ReasoningStep {
        if key.code == KeyCode::Esc {
            return ReasoningStep::Cancel;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('s' | 'S'))
        {
            return ReasoningStep::Done;
        }
        if let Choice::Chose(value) = self.picker.key(key) {
            self.choose(&value);
        }
        ReasoningStep::Stay
    }

    fn choose(&mut self, value: &str) {
        match value {
            "inherit" => self.state = Reasoning::Inherit,
            "disabled" => self.state = Reasoning::Off,
            _ => {
                let Some(level) = value.strip_prefix("level:") else {
                    return;
                };
                let selected = match &self.state {
                    Reasoning::Levels(entries) => entries.iter().any(|(known, _)| known == level),
                    _ => false,
                };
                let mut entries = match &self.state {
                    Reasoning::Levels(entries) => entries.clone(),
                    _ => Vec::new(),
                };
                if selected {
                    if let Some((_, wire)) = entries.iter().find(|(known, _)| known == level) {
                        self.remember(level, wire.clone());
                    }
                    entries.retain(|(known, _)| known != level);
                    self.state = if entries.is_empty() {
                        // No empty explicit selection: clearing every level
                        // returns to the inherited state.
                        Reasoning::Inherit
                    } else {
                        Reasoning::Levels(entries)
                    };
                } else {
                    let wire = self
                        .remembered
                        .iter()
                        .find(|(known, _)| known == level)
                        .map(|(_, wire)| wire.clone())
                        .unwrap_or_else(|| Some(level.to_owned()));
                    self.remember(level, wire.clone());
                    entries.push((level.to_owned(), wire));
                    self.state = Reasoning::Levels(entries);
                }
            }
        }
        self.refresh();
    }

    fn remember(&mut self, level: &str, wire: Option<String>) {
        if let Some((_, remembered)) = self.remembered.iter_mut().find(|(known, _)| known == level)
        {
            *remembered = wire;
        } else {
            self.remembered.push((level.to_owned(), wire));
        }
    }
}

impl ModelForm {
    fn edit(index: Option<usize>, model: &CustomModel) -> Self {
        let mut fields: [Composer; 6] = Default::default();
        fields[0].set(&model.id);
        fields[1].set(model.name.as_deref().unwrap_or(""));
        fields[2].set(
            &model
                .context_window
                .map(|n| n.to_string())
                .unwrap_or_default(),
        );
        fields[3].set(&model.max_tokens.map(|n| n.to_string()).unwrap_or_default());
        fields[4].set(
            &model
                .input
                .as_ref()
                .map(|input| input.join(","))
                .unwrap_or_default(),
        );
        fields[5].set(&reasoning_text(&model.reasoning));
        Self {
            index,
            focus: 0,
            fields,
            error: None,
            notice: None,
            reasoning: None,
        }
    }

    fn open_reasoning(&mut self, levels: &[String]) {
        match ReasoningPicker::open(self.fields[5].text(), levels) {
            Ok(reasoning) => {
                self.reasoning = Some(reasoning);
                self.error = None;
                self.notice = None;
            }
            Err(error) => self.error = Some(error),
        }
    }

    /// The edited model; untouched fields keep their loaded values.
    fn model(
        &self,
        original: Option<&CustomModel>,
        levels: &[String],
        modalities: &[String],
    ) -> Result<CustomModel, String> {
        let text = |index: usize| self.fields[index].text().trim().to_owned();
        let id = text(0);
        if id.is_empty() {
            return Err("A model needs an ID".into());
        }
        let number = |index: usize, label: &str| -> Result<Option<u64>, String> {
            let value = text(index);
            if value.is_empty() {
                return Ok(None);
            }
            value
                .replace(['_', ','], "")
                .parse::<u64>()
                .ok()
                .filter(|n| *n >= 1)
                .map(Some)
                .ok_or_else(|| format!("{label} must be a whole number of tokens"))
        };
        let input = text(4);
        let input = if input.is_empty() {
            None
        } else {
            let list: Vec<String> = input
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if let Some(unknown) = list
                .iter()
                .find(|m| !modalities.is_empty() && !modalities.contains(m))
            {
                return Err(format!(
                    "Unknown input type {unknown}; Harness offers {}",
                    modalities.join(", ")
                ));
            }
            Some(list)
        };
        // A loaded model may carry level names this Harness schema no longer
        // advertises. Keep those names valid for an unrelated edit; they are
        // already Harness-accepted configuration. New unlisted names are still
        // rejected here, and any changed map is validated by Harness on save.
        let preserved: Vec<&str> = original
            .map(|model| match &model.reasoning {
                Reasoning::Levels(entries) => {
                    entries.iter().map(|(level, _)| level.as_str()).collect()
                }
                Reasoning::Inherit | Reasoning::Off => Vec::new(),
            })
            .unwrap_or_default();
        let reasoning = parse_reasoning_allowing(&text(5), levels, &preserved)?;
        let base = original.cloned().unwrap_or_default();
        Ok(CustomModel {
            id,
            name: Some(text(1)).filter(|s| !s.is_empty()),
            context_window: number(2, "Context window")?,
            max_tokens: number(3, "Max output")?,
            input,
            reasoning,
            extra: base.extra,
        })
    }
}

/// Only the fields that differ from the loaded model, so unchanged inherited
/// values are never materialized into the profile.
fn patch(original: Option<&CustomModel>, model: &CustomModel) -> ModelPatch {
    let base = original.cloned().unwrap_or_default();
    fn changed<T: Clone + PartialEq>(before: &Option<T>, after: &Option<T>) -> Change<T> {
        (before != after).then(|| after.clone())
    }
    ModelPatch {
        name: changed(&base.name, &model.name),
        context_window: changed(&base.context_window, &model.context_window),
        max_tokens: changed(&base.max_tokens, &model.max_tokens),
        input: changed(&base.input, &model.input),
        reasoning: (base.reasoning != model.reasoning).then(|| model.reasoning.clone()),
    }
}

fn reasoning_text(reasoning: &Reasoning) -> String {
    match reasoning {
        Reasoning::Inherit => String::new(),
        Reasoning::Off => "-".into(),
        Reasoning::Levels(levels) => levels
            .iter()
            .map(|(level, wire)| match wire {
                Some(wire) if wire == level => level.clone(),
                Some(wire) => format!("{level}={wire}"),
                None => format!("{level}="),
            })
            .collect::<Vec<_>>()
            .join(","),
    }
}

fn reasoning_summary(reasoning: &Reasoning) -> String {
    match reasoning {
        Reasoning::Inherit => "Reasoning inherited".into(),
        Reasoning::Off => "Reasoning disabled".into(),
        Reasoning::Levels(_) => format!("Reasoning: {}", reasoning_text(reasoning)),
    }
}

fn parse_reasoning(text: &str, levels: &[String]) -> Result<Reasoning, String> {
    parse_reasoning_allowing(text, levels, &[])
}

/// Parse the advanced text syntax. `preserved` names levels the edited model
/// already had even though the current schema does not advertise them; those
/// are carried through unchanged edits instead of being rejected locally.
fn parse_reasoning_allowing(
    text: &str,
    levels: &[String],
    preserved: &[&str],
) -> Result<Reasoning, String> {
    if text.is_empty() {
        return Ok(Reasoning::Inherit);
    }
    if text == "-" {
        return Ok(Reasoning::Off);
    }
    let mut parsed = Vec::new();
    for part in text
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let (level, wire) = match part.split_once('=') {
            Some((level, "")) => (level.trim(), None),
            Some((level, wire)) => (level.trim(), Some(wire.trim().to_owned())),
            None => (part, Some(part.to_owned())),
        };
        if !levels.is_empty()
            && !levels.iter().any(|known| known == level)
            && !preserved.contains(&level)
        {
            return Err(format!(
                "Unknown reasoning level {level}; Harness offers {}",
                levels.join(", ")
            ));
        }
        if parsed
            .iter()
            .any(|(known, _): &(String, Option<String>)| known == level)
        {
            return Err(format!("Reasoning level {level} is listed twice"));
        }
        parsed.push((level.to_owned(), wire));
    }
    Ok(Reasoning::Levels(parsed))
}

fn model_details(model: &CustomModel) -> String {
    let mut parts = Vec::new();
    if let Some(name) = &model.name {
        parts.push(name.clone());
    }
    if let Some(window) = model.context_window {
        parts.push(format!("{} ctx", compact(window)));
    }
    if let Some(output) = model.max_tokens {
        parts.push(format!("{} out", compact(output)));
    }
    if let Some(input) = &model.input {
        parts.push(input.join("+"));
    }
    parts.join(" · ")
}

fn compact(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1000 && tokens.is_multiple_of(1000) {
        format!("{}k", tokens / 1000)
    } else {
        tokens.to_string()
    }
}

/// Ordinary single-line editing; returns whether the text changed.
fn edit(field: &mut Composer, key: KeyEvent) -> bool {
    let before = field.revision();
    match key.code {
        KeyCode::Backspace => field.backspace(),
        KeyCode::Delete => field.delete(),
        KeyCode::Left => field.left(),
        KeyCode::Right => field.right(),
        KeyCode::Home => field.home(),
        KeyCode::End => field.end(),
        KeyCode::Char(ch)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            field.insert(ch)
        }
        _ => {}
    }
    field.revision() != before
}

#[cfg(test)]
mod tests;
