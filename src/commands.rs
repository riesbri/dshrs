/// Frontend slash commands. Anything else starting with `/` goes to Harness,
/// after a question if nobody knows the name (`app/unknown_command.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    History,
    Find,
    Clear,
    New,
    Status,
    Resume,
    Cd,
    Image,
    Attach,
    Detach,
    Providers,
    Model,
    UpdateCatalog,
    Theme,
    Reasoning,
    Thinking,
    View,
    Diffs,
    Session,
    Sessions,
    Turns,
    Older,
    Work,
    Usage,
    Context,
    Cache,
    Todos,
    Skills,
    Enter,
    Queue,
    Quit,
    /// Native Harness commands, sent as prompts through `session/query`.
    Compact,
    Plan,
    Permission,
    Goal,
    Feedback,
    Export,
    Voice,
    Settings,
}

use std::borrow::Cow;

pub const THINKING_MODES: [(&str, &str); 3] = [
    (
        "collapsed",
        "First line of each thought; click ✻ to expand one",
    ),
    ("full", "Every thought in full"),
    ("hidden", "No reasoning in the transcript"),
];
pub const ENTER_MODES: [(&str, &str); 2] = [
    ("steer", "Enter joins the running turn at its next step"),
    ("queue", "Enter queues a follow-up turn while one runs"),
];

pub enum VoiceArg {
    On,
    Off,
    Status,
    Tap,
}

impl VoiceArg {
    pub fn parse(arg: &str) -> Option<Self> {
        Some(match arg {
            "" | "on" => Self::On,
            "off" => Self::Off,
            "status" => Self::Status,
            "tap" => Self::Tap,
            _ => return None,
        })
    }
}

impl Command {
    pub fn native(self) -> bool {
        self.native_form("") != NativeForm::Frontend
    }

    /// The first advertised name for this command, or empty when hidden.
    pub fn name(self) -> &'static str {
        COMMANDS
            .iter()
            .find(|(candidate, _, _)| *candidate == self)
            .map_or("", |(_, name, _)| *name)
    }

    /// Completes to `/name ` instead of running without an argument.
    pub fn needs_argument(self) -> bool {
        matches!(
            self,
            Self::Cd | Self::Image | Self::Attach | Self::Permission | Self::Goal
        )
    }

    /// Whether it works with a subagent's conversation on screen: it is about
    /// that subagent then, or about none. The others are the main agent's.
    pub fn works_beside_agents(self) -> bool {
        matches!(
            self,
            Self::Help
                | Self::History
                | Self::Find
                | Self::View
                | Self::Diffs
                | Self::Thinking
                | Self::Theme
                | Self::Enter
                | Self::Settings
                | Self::Work
                | Self::Model
                | Self::Reasoning
                | Self::Skills
                | Self::Session
                | Self::Usage
                | Self::Context
                | Self::Cache
                | Self::Todos
                | Self::Voice
                | Self::Quit
        )
    }

    /// Usage guidance for a malformed frontend argument. Free text, paths,
    /// and provider-owned values keep their spelling; only the command name folds case.
    pub fn local_usage(self, arg: &str) -> Option<&'static str> {
        if arg.is_empty() {
            return None;
        }
        match self {
            Self::Help => Some("/help"),
            Self::History => Some("/history"),
            Self::Clear => Some("/clear"),
            Self::New => Some("/new"),
            Self::Status => Some("/status"),
            Self::Detach => Some("/detach"),
            Self::Providers => Some("/providers"),
            Self::Settings => Some("/settings"),
            Self::Theme => Some("/theme"),
            Self::Session => Some("/session"),
            Self::Turns => Some("/turns"),
            Self::Older => Some("/older"),
            Self::Work => Some("/work"),
            Self::Usage => Some("/usage"),
            Self::Context => Some("/context"),
            Self::Cache => Some("/cache"),
            Self::Todos => Some("/todos"),
            Self::Skills => Some("/skills"),
            Self::Quit => Some("/quit or /exit"),
            Self::Thinking if !THINKING_MODES.iter().any(|(mode, _)| *mode == arg) => {
                Some("/thinking [collapsed|full|hidden]")
            }
            Self::View if crate::transcript::Display::parse(arg).is_none() => {
                Some("/view [focus|normal|detailed]")
            }
            Self::Diffs if !matches!(arg, "on" | "off") => Some("/diffs [on|off]"),
            Self::Enter if !ENTER_MODES.iter().any(|(mode, _)| *mode == arg) => {
                Some("/enter [queue|steer]")
            }
            Self::Queue if arg != "clear" => Some("/queue [clear]"),
            Self::Voice if VoiceArg::parse(arg).is_none() => Some("/voice [on|off|status|tap]"),
            Self::UpdateCatalog if arg != "rollback" => Some("/update-catalog [rollback]"),
            Self::Model if malformed_model(arg) => {
                Some("/model [filter or PROVIDER/MODEL [effort]]")
            }
            Self::Reasoning if arg.split_whitespace().nth(1).is_some() => {
                Some("/reasoning [effort or default]")
            }
            Self::Resume
            | Self::Cd
            | Self::Image
            | Self::Attach
            | Self::Find
            | Self::Sessions
            | Self::Thinking
            | Self::View
            | Self::Diffs
            | Self::Enter
            | Self::Queue
            | Self::Voice
            | Self::UpdateCatalog
            | Self::Model
            | Self::Reasoning
            | Self::Compact
            | Self::Plan
            | Self::Permission
            | Self::Goal
            | Self::Feedback
            | Self::Export => None,
        }
    }

    /// Classify a recognized command using the pinned SDK's query-input rules.
    /// Availability remains subject to the effective upstream command registry.
    fn native_form(self, argument: &str) -> NativeForm {
        match self {
            Self::Feedback | Self::Export => NativeForm::Unsupported,
            Self::Compact if !argument.is_empty() => NativeForm::Usage("/compact"),
            Self::Permission if argument.is_empty() => NativeForm::PermissionPicker,
            Self::Compact | Self::Permission | Self::Plan | Self::Goal => NativeForm::Supported,
            _ => NativeForm::Frontend,
        }
    }
}

fn malformed_model(arg: &str) -> bool {
    let mut words = arg.split_whitespace();
    let first = words.next().unwrap_or_default();
    if let Some((provider, model)) = first.split_once('/') {
        provider.is_empty() || model.is_empty() || words.nth(1).is_some()
    } else {
        words.next().is_some()
    }
}

/// The slash menu lists commands in this order: everyday ones first, then by
/// what they act on. Every alias follows its main name.
pub const COMMANDS: [(Command, &str, &str); 40] = [
    // Everyday.
    (
        Command::Model,
        "/model",
        "Choose the model (/model provider/model [effort])",
    ),
    (
        Command::Sessions,
        "/sessions",
        "Reopen past sessions or search them (/sessions <query>)",
    ),
    (Command::New, "/new", "Start a new Harness session"),
    (
        Command::Clear,
        "/clear",
        "Clear the screen; Harness keeps the session",
    ),
    (
        Command::Compact,
        "/compact",
        "Harness · compact the conversation context",
    ),
    (
        Command::Plan,
        "/plan",
        "Harness · enter plan mode (/plan off leaves)",
    ),
    (
        Command::Permission,
        "/permissions",
        "Choose a permission preset (/permissions [preset])",
    ),
    (
        Command::Reasoning,
        "/reasoning",
        "Set reasoning effort for the next steps",
    ),
    (Command::Help, "/help", "Keyboard shortcuts"),
    // This session.
    (
        Command::Resume,
        "/resume",
        "Reopen a session: pick one, or /resume <id>",
    ),
    (
        Command::Session,
        "/session",
        "This session: title, model, directory, usage",
    ),
    (
        Command::Status,
        "/status",
        "Show model, directory and session",
    ),
    (
        Command::Cd,
        "/cd",
        "Change the session directory: /cd <path>",
    ),
    (Command::Usage, "/usage", "Tokens this session has consumed"),
    (
        Command::Context,
        "/context",
        "Toggle the footer context meter or inspect occupancy",
    ),
    (
        Command::Cache,
        "/cache",
        "Toggle the footer cache rate or inspect cached usage",
    ),
    (Command::Todos, "/todos", "Show Harness's current todo list"),
    (
        Command::History,
        "/history",
        "Recall recent prompts in this session",
    ),
    (
        Command::Find,
        "/find",
        "Find text in the recent transcript (/find [query])",
    ),
    (
        Command::Older,
        "/older",
        "Browse saved transcript pages; the live session stays",
    ),
    (
        Command::Turns,
        "/turns",
        "Inspect turn previews, changed files and diffs",
    ),
    (
        Command::Work,
        "/work",
        "Inspect subagents, workflows, jobs and schedules",
    ),
    (
        Command::Goal,
        "/goal",
        "Harness · work toward a goal: /goal <objective>",
    ),
    (
        Command::Skills,
        "/skills",
        "Browse skills you can invoke with /name",
    ),
    (
        Command::Queue,
        "/queue",
        "Count queued prompts; /queue clear cancels them",
    ),
    // Attachments.
    (Command::Image, "/image", "Attach an image: /image <path>"),
    (
        Command::Attach,
        "/attach",
        "Attach any file verbatim: /attach <path>",
    ),
    (Command::Detach, "/detach", "Remove staged images"),
    (
        Command::Voice,
        "/voice",
        "Voice dictation: /voice on|off|status|tap",
    ),
    // Display and input.
    (
        Command::View,
        "/view",
        "Transcript view: focus, normal or detailed",
    ),
    (
        Command::Thinking,
        "/thinking",
        "Show reasoning collapsed, in full, or not at all",
    ),
    (
        Command::Diffs,
        "/diffs",
        "Show applied edit diffs inline (/diffs on|off)",
    ),
    (
        Command::Theme,
        "/theme",
        "Switch palette: Tide, Ember, Paper, High contrast",
    ),
    (
        Command::Enter,
        "/enter",
        "While a turn runs, Enter queues or steers",
    ),
    // Setup and exit.
    (
        Command::Model,
        "/models",
        "Browse models from every active provider",
    ),
    (
        Command::Providers,
        "/providers",
        "Add, sign in to or remove model providers",
    ),
    (
        Command::Settings,
        "/settings",
        "Configure reviewed Harness settings",
    ),
    (
        Command::UpdateCatalog,
        "/update-catalog",
        "Update Pi AI for the next launch (or roll it back)",
    ),
    (Command::Quit, "/quit", "Exit dshrs"),
    (Command::Quit, "/exit", "Exit dshrs"),
];

/// Commands matching a draft like `/hi`: prefix matches first, then substring.
pub fn suggestions(draft: &str) -> Vec<(Command, &'static str, &'static str)> {
    let Some(query) = draft.strip_prefix('/') else {
        return Vec::new();
    };
    if query.contains(char::is_whitespace) {
        return Vec::new();
    }
    let query = query.to_ascii_lowercase();
    let mut found: Vec<_> = COMMANDS
        .iter()
        .filter(|(_, name, _)| name[1..].starts_with(&query))
        .copied()
        .collect();
    found.extend(
        COMMANDS
            .iter()
            .filter(|(_, name, _)| !name[1..].starts_with(&query) && name[1..].contains(&query))
            .copied(),
    );
    // A complete name wins, so `/session` does not open `/sessions`.
    if let Some(index) = found.iter().position(|(_, name, _)| name[1..] == query) {
        let exact = found.remove(index);
        found.insert(0, exact);
    }
    found
}

/// How a recognized local command is treated by the SDK query path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeForm {
    /// The SDK supports this built-in command form.
    Supported,
    /// The SDK would silently send this form to the model instead.
    Unsupported,
    Usage(&'static str),
    PermissionPicker,
    InvalidSeparator,
    /// This is a frontend command, not a native built-in.
    Frontend,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Invocation<'a> {
    pub command: Command,
    pub argument: &'a str,
    name: &'a str,
    canonical: &'static str,
    name_start: usize,
    line: &'a str,
    native_form: NativeForm,
}

impl<'a> Invocation<'a> {
    pub fn native_form(&self) -> NativeForm {
        self.native_form
    }

    /// For the case-sensitive SDK only. The alias, separator, and argument are
    /// otherwise unchanged; the app can retain the original text for history.
    pub fn native_text(&self) -> Cow<'a, str> {
        if self.native_form != NativeForm::Supported || self.name == self.canonical {
            return Cow::Borrowed(self.line);
        }
        let mut text = self.line.to_owned();
        text.replace_range(
            self.name_start..self.name_start + self.name.len(),
            self.canonical,
        );
        Cow::Owned(text)
    }
}

const HIDDEN_NAMES: [(Command, &str); 9] = [
    (Command::Goal, "/目标"),
    (Command::Plan, "/计划"),
    (Command::Compact, "/压缩"),
    (Command::Permission, "/permission"),
    (Command::Permission, "/权限"),
    (Command::Feedback, "/feedback"),
    (Command::Feedback, "/反馈"),
    (Command::Export, "/export"),
    (Command::Export, "/导出"),
];

/// A complete reserved name and its argument (empty when none), not a prefix.
pub fn exact(line: &str) -> Option<Invocation<'_>> {
    let local = invocation(line, char::is_whitespace);
    if local.as_ref().is_some_and(|input| !input.command.native()) {
        return local;
    }
    // The pinned SDK uses JavaScript trim and /\s/u. Its whitespace differs
    // from Rust only at FEFF (accepted) and 0085 (not accepted). Keep local path
    // semantics, but classify native forms as they will actually be received.
    if !line.contains(['\u{feff}', '\u{0085}']) {
        return local;
    }
    invocation(line, |ch| {
        ch == '\u{feff}' || (ch != '\u{0085}' && ch.is_whitespace())
    })
    .filter(|input| input.command.native())
    .or_else(|| {
        local.map(|mut input| {
            if input.native_form == NativeForm::Supported {
                input.native_form = NativeForm::InvalidSeparator;
            }
            input
        })
    })
}

fn invocation(line: &str, whitespace: fn(char) -> bool) -> Option<Invocation<'_>> {
    let trimmed = line.trim_start_matches(whitespace);
    let name_start = line.len() - trimmed.len();
    let end = trimmed.find(whitespace).unwrap_or(trimmed.len());
    let (name, argument) = trimmed.split_at(end);
    let argument = argument.trim_matches(whitespace);
    let (command, canonical) = COMMANDS
        .iter()
        .map(|&(command, name, _)| (command, name))
        .chain(HIDDEN_NAMES)
        .find(|&(_, candidate)| candidate.eq_ignore_ascii_case(name))?;
    // The advertised plural is a frontend name; the pinned native command is
    // still `/permission`, including the localized alias left unchanged.
    let canonical = if command == Command::Permission && canonical == "/permissions" {
        "/permission"
    } else {
        canonical
    };
    Some(Invocation {
        command,
        argument,
        name,
        canonical,
        name_start,
        line,
        native_form: command.native_form(argument),
    })
}

#[cfg(test)]
mod tests;
