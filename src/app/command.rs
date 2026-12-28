//! Runs slash commands.

use super::{App, Connection, Effect, InfoFor, Tone, thinking_id};
use crate::{
    commands::{self, Command},
    display::safe_text,
    inspection::Kind as InspectionKind,
    modal::{Modal, PickerKind},
    picker::{Item, Picker},
    review_ui::Review,
    transcript::{Cell, Display},
    transport::{Control, ModelChange},
    voice,
};
use std::time::Instant;

impl App {
    pub(super) fn run(&mut self, command: Command) -> Option<Effect> {
        if self.viewing() && !command.works_beside_agents() {
            let text = format!("{} applies to the main agent · esc returns", command.name());
            self.notify(text, Tone::Warning);
            return None;
        }
        if command.native() && (!command.needs_argument() || command == Command::Permission) {
            // A partial popup selection is completed as before. An exact
            // spelling stays in the draft; only the wire text needs folding.
            if !commands::exact(self.draft.text()).is_some_and(|input| input.command == command) {
                let name = command.name();
                self.draft.set(name);
            }
            self.popup = 0;
            return self.submit();
        }
        if command.needs_argument() {
            // These need an argument: complete the name and let the user type it.
            let name = command.name();
            self.draft.set(&format!("{name} "));
            return None;
        }
        self.run_with(command, String::new())
    }

    pub(super) fn run_with(&mut self, command: Command, argument: String) -> Option<Effect> {
        // Slash-menu Enter can dispatch here without going through submit().
        if self.cwd_pending {
            self.notify("Wait for /cd to finish · draft kept", Tone::Warning);
            return None;
        }
        if let Some(usage) = command.local_usage(&argument) {
            self.notify(format!("Usage: {usage}"), Tone::Warning);
            return None;
        }
        if command.needs_argument() && argument.is_empty() {
            return self.run(command);
        }
        let local = matches!(
            command,
            Command::Help
                | Command::Quit
                | Command::Voice
                | Command::History
                | Command::Clear
                | Command::Status
                | Command::Theme
                | Command::Thinking
                | Command::View
                | Command::Diffs
                | Command::Find
                | Command::Enter
        ) || (command == Command::Queue && argument.is_empty());
        let allowed = match self.connection {
            Connection::Ready => true,
            Connection::Unattached => {
                local || matches!(command, Command::New | Command::Resume | Command::Sessions)
            }
            _ => local,
        };
        if !allowed {
            let hint = if self.connection == Connection::Unattached {
                "Use /new to start a fresh session, or /resume to retry."
            } else {
                "Wait for Harness to be ready."
            };
            self.notify(hint, Tone::Warning);
            return None;
        }
        if self.viewing() && matches!(command, Command::Model | Command::Reasoning) {
            return self.route_agent(command, &argument);
        }
        if self.model_change == ModelChange::Pending
            && (matches!(command, Command::New | Command::Model | Command::Reasoning)
                || (command == Command::Resume && !argument.is_empty()))
        {
            self.notify("Wait for the current model selection", Tone::Warning);
            return None;
        }
        if command == Command::Detach && self.submitted_images != 0 {
            self.notify("Wait for Harness to accept the attachments", Tone::Warning);
            return None;
        }
        if command == Command::Cd && self.busy() {
            self.notify(
                "Wait for the session to settle before /cd · draft kept",
                Tone::Warning,
            );
            return None;
        }
        if self.busy() {
            let refusal = match command {
                Command::New => Some("Wait for the current turn before /new · draft kept"),
                Command::Resume if !argument.is_empty() => {
                    Some("Wait for the current turn before /resume · draft kept")
                }
                _ => None,
            };
            if let Some(refusal) = refusal {
                self.notify(refusal, Tone::Warning);
                return None;
            }
        }
        if command == Command::Image && !self.image_slot_free() {
            return None;
        }
        if command == Command::Reasoning && !argument.is_empty() && !self.model_selected() {
            return None;
        }
        // From here on the command runs: history keeps it.
        self.drop_command(command);
        match command {
            Command::Find => self.open_find(&argument),
            Command::Help => self.modal = Some(Modal::Help),
            Command::Voice => match commands::VoiceArg::parse(&argument).expect("validated /voice")
            {
                commands::VoiceArg::On => {
                    self.voice_set_mode(voice::Mode::Hold);
                    self.notify("Voice enabled · hold Space to talk", Tone::Info);
                }
                commands::VoiceArg::Tap => {
                    self.voice_set_mode(voice::Mode::Tap);
                    self.notify("Voice enabled · press Space to start/stop", Tone::Info);
                }
                commands::VoiceArg::Off => {
                    self.voice_set_mode(voice::Mode::Disabled);
                    self.notify("Voice disabled", Tone::Info);
                }
                commands::VoiceArg::Status => self.notify(
                    format!(
                        "Voice {:?} · {}",
                        self.voice_mode,
                        if cfg!(feature = "voice") {
                            "cloud backend: DEEPGRAM_API_KEY"
                        } else {
                            "capture requires rebuild with --features voice"
                        }
                    ),
                    Tone::Info,
                ),
            },
            Command::History => self.modal = Some(Modal::history()),
            Command::Clear => {
                self.cancel_selection();
                self.transcript.clear();
                self.viewport.follow_tail();
                self.notify("Screen cleared · Harness keeps the session", Tone::Info);
            }
            Command::New => {
                self.begin_switch_to(None);
                return Some(Effect::NewSession);
            }
            Command::Status => {
                let info = &self.info;
                self.transcript.push(Cell::Notice(format!(
                    "model {} · directory {} · session {}",
                    safe_text(&info.model),
                    safe_text(&info.cwd),
                    safe_text(&info.session)
                )));
                self.viewport.follow_tail();
            }
            Command::Resume if argument.is_empty() => {
                return self.open_sessions_picker();
            }
            Command::Resume => {
                self.begin_switch_to(Some(&argument));
                return Some(Effect::Resume(argument));
            }
            Command::Cd => {
                self.cwd_pending = true;
                return Some(Effect::Cd(argument));
            }
            Command::Image => return Some(Effect::Attach(argument)),
            Command::Attach => {
                self.notify(format!("Attaching {argument}…"), Tone::Info);
                return Some(Effect::Control(Control::AttachFile { path: argument }));
            }
            Command::Detach => {
                let count = self.staged.len();
                self.clear_staged();
                self.notify(format!("Removed {count} staged attachment(s)"), Tone::Info);
                return Some(Effect::Control(Control::DetachFiles));
            }
            Command::Quit => return Some(Effect::Quit),
            Command::Compact
            | Command::Plan
            | Command::Permission
            | Command::Goal
            | Command::Feedback
            | Command::Export => {}
            Command::Providers => return self.open_providers(),
            Command::Settings => return self.open_settings(),
            Command::UpdateCatalog => {
                return Some(Effect::UpdateCatalog {
                    rollback: !argument.is_empty(),
                });
            }
            Command::Turns => return self.open_review(Review::turns()),
            Command::Older => return self.open_review(Review::older(self.older_anchor)),
            Command::Work => return self.open_work(Instant::now()),
            Command::Sessions if !argument.is_empty() => {
                return self.open_review(Review::search(argument));
            }
            Command::Sessions => return self.open_sessions_picker(),
            Command::Session => return self.open_inspection(InspectionKind::Session),
            Command::Usage => return self.open_inspection(InspectionKind::Usage),
            Command::Context => {
                self.open_context_picker();
                return None;
            }
            Command::Cache => {
                self.open_cache_picker();
                return None;
            }
            Command::Reasoning if argument.is_empty() => {
                self.supersede_reasoning_cycle();
                return self.ask_info(InfoFor::Reasoning);
            }
            Command::Reasoning => return self.set_effort(&argument),
            Command::View => {
                if let Some(display) = Display::parse(&argument) {
                    self.set_display(display);
                    self.prefer("view", display.id());
                    return None;
                }
                let current = self.display.id();
                self.open_mode_picker(
                    PickerKind::DisplayModes,
                    "Transcript view",
                    "enter choose · esc close · ctrl+o toggles detailed",
                    Display::MODES.iter().map(|&(_, id, detail)| (id, detail)),
                    current,
                );
            }
            Command::Diffs => self.set_diffs(&argument),
            Command::Thinking => {
                if !argument.is_empty() {
                    self.set_thinking(&argument);
                    return None;
                }
                let current = thinking_id(self.thinking);
                self.open_mode_picker(
                    PickerKind::ThinkingModes,
                    "Thinking",
                    "enter choose · esc close",
                    commands::THINKING_MODES.iter().copied(),
                    current,
                );
            }
            Command::Todos => return self.open_inspection(InspectionKind::Todos),
            Command::Skills => {
                let picker = Picker::new(
                    "Skills",
                    "enter writes /name into the prompt · esc close",
                    "loading skills from Harness…",
                );
                self.open_picker(PickerKind::Skills, picker);
                return Some(Effect::Control(Control::Skills));
            }
            Command::Enter => {
                if !argument.is_empty() {
                    self.set_enter(&argument);
                    return None;
                }
                let current = if self.steer { "steer" } else { "queue" };
                self.open_mode_picker(
                    PickerKind::EnterModes,
                    "Enter while busy",
                    "enter choose · esc close",
                    commands::ENTER_MODES.iter().copied(),
                    current,
                );
            }
            Command::Queue if argument.is_empty() => {
                let text = match self.waiting().count() {
                    0 => "No queued prompts · /queue clear cancels queued prompts".to_owned(),
                    1 => "1 queued prompt · /queue clear cancels it".to_owned(),
                    count => format!("{count} queued prompts · /queue clear cancels them"),
                };
                self.notify(text, Tone::Info);
            }
            // Harness owns the queue: the rows change only with its splices
            // and the result is reported once it answers.
            Command::Queue => {
                self.clear_waiting_shell();
                return Some(Effect::Control(Control::ClearQueue));
            }
            Command::Theme => {
                let previous = crate::theme::Palette::current();
                let current = previous.theme().id;
                let items = crate::theme::THEMES
                    .iter()
                    .map(|theme| Item {
                        search: String::new(),
                        label: theme.name.to_owned(),
                        badge: (theme.id == current).then(|| ("current".into(), Tone::Info)),
                        detail: theme.description.to_owned(),
                        value: theme.id.to_owned(),
                    })
                    .collect();
                let mut picker = Picker::new(
                    "Theme",
                    "↑↓ preview · enter keep · esc/ctrl+c restore",
                    "no palettes",
                )
                .with_items(items)
                .docked();
                picker.select_value(current);
                self.open_picker(PickerKind::Themes { previous }, picker);
            }
            Command::Model if argument.is_empty() => return self.open_models(""),
            Command::Model => {
                let mut parts = argument.split_whitespace();
                let route = parts.next().unwrap_or_default().to_owned();
                if !route.contains('/') {
                    return self.open_models(&route);
                }
                self.supersede_reasoning_cycle();
                self.notify(format!("Switching to {route}"), Tone::Info);
                return Some(Effect::Control(Control::SelectModel {
                    route,
                    // `default` means the provider default here too, as in
                    // /reasoning: send no effort rather than the literal id.
                    effort: parts
                        .next()
                        .filter(|id| *id != "default")
                        .map(str::to_owned),
                }));
            }
        }
        None
    }
}
