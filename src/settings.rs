//! Reviewed Harness-backed settings: typed definitions and bridge wire codec.
//!
//! Harness owns values, validation, defaults, layers and persistence. This
//! module names the few settings the native frontend exposes, validates
//! allowlisted bridge replies and keeps presentation metadata beside each
//! definition. Adding a setting means adding a bridge table row, a [`SettingId`]
//! / [`SettingDef`] here and an editor arm if it needs a new value kind.
use serde_json::{Value, json};

mod subagents;
pub use subagents::{ModelRoute, SubagentModels, SubagentOutcome};

/// The DeepSeek listing timeout schema upper bound (2^31 - 1 ms).
pub const MAX_TIMEOUT_MS: f64 = 2_147_483_647.0;

/// More active subagents than this come with a warning.
const MANY_SUBAGENTS: f64 = 32.0;

/// Stable wire identifiers for reviewed settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SettingId {
    ActiveSubagents,
    DeepSeekApiKeyModelTimeout,
    DeepSeekAccountModelTimeout,
}

impl SettingId {
    pub const ALL: [Self; 3] = [
        Self::ActiveSubagents,
        Self::DeepSeekApiKeyModelTimeout,
        Self::DeepSeekAccountModelTimeout,
    ];

    pub const fn wire(self) -> &'static str {
        match self {
            Self::ActiveSubagents => "subagent.maxActiveSubagents",
            Self::DeepSeekApiKeyModelTimeout => "deepseek-official.modelsTimeoutMs",
            Self::DeepSeekAccountModelTimeout => "deepseek-account.modelsTimeoutMs",
        }
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|id| id.wire() == value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingCategory {
    Subagents,
    Providers,
}

impl SettingCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Subagents => "Subagents",
            Self::Providers => "Providers",
        }
    }
}

/// What a setting's number means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    Milliseconds,
    Subagents,
}

impl ValueKind {
    fn valid(self, value: f64) -> bool {
        match self {
            Self::Milliseconds => value.is_finite() && value > 0.0 && value <= MAX_TIMEOUT_MS,
            Self::Subagents => value >= 1.0 && value.fract() == 0.0 && value < (1_u64 << 53) as f64,
        }
    }

    pub fn format(self, value: f64) -> String {
        match self {
            Self::Milliseconds => format_ms(value),
            Self::Subagents => format!("{value} at once"),
        }
    }

    /// Whether the editor takes a typed number besides the presets.
    pub fn typed(self) -> bool {
        self == Self::Subagents
    }

    /// What to know before choosing this value.
    pub fn warning(self, value: f64) -> Option<&'static str> {
        (self == Self::Subagents && value > MANY_SUBAGENTS).then_some(
            "That is a lot at once: expect provider rate limits, and costs that add up quickly.",
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset {
    pub value: u64,
    pub detail: &'static str,
}

pub const TIMEOUT_PRESETS: &[Preset] = &[
    Preset {
        value: 300,
        detail: "Fast fallback",
    },
    Preset {
        value: 500,
        detail: "Short wait",
    },
    Preset {
        value: 750,
        detail: "Balanced",
    },
    Preset {
        value: 1_000,
        detail: "More time for discovery",
    },
    Preset {
        value: 2_000,
        detail: "Patient discovery",
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingDef {
    pub id: SettingId,
    pub category: SettingCategory,
    /// Provider identity shown wherever the setting is listed or edited.
    pub provider: &'static str,
    /// Distinguishing provider label that still fits narrow terminals.
    pub short_provider: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub kind: ValueKind,
    pub presets: &'static [Preset],
}

const DESCRIPTION: &str = "Shorter waits reduce startup delays, but timeouts fall back to bundled model info; newly listed models, metadata and admission checks may be unavailable until a refresh succeeds. Affects model discovery, not inference timeouts; takes effect on the next launch.";

const ACTIVE_SUBAGENTS: SettingDef = SettingDef {
    id: SettingId::ActiveSubagents,
    category: SettingCategory::Subagents,
    provider: "Subagents",
    short_provider: "Subagents",
    name: "Active at once",
    description: "How many subagents a session may run at the same time, workflows included. The rest of a workflow waits its turn. A change applies to the next subagent or workflow; running ones finish.",
    kind: ValueKind::Subagents,
    presets: &[
        Preset {
            value: 4,
            detail: "Easy on rate limits",
        },
        Preset {
            value: 16,
            detail: "Larger workflows",
        },
        Preset {
            value: 32,
            detail: "Swarms",
        },
        Preset {
            value: 64,
            detail: "Check your rate limits first",
        },
    ],
};

const DEEPSEEK_API_KEY: SettingDef = SettingDef {
    id: SettingId::DeepSeekApiKeyModelTimeout,
    category: SettingCategory::Providers,
    provider: "DeepSeek · API key",
    short_provider: "API key",
    name: "Model discovery timeout",
    description: DESCRIPTION,
    kind: ValueKind::Milliseconds,
    presets: TIMEOUT_PRESETS,
};

const DEEPSEEK_ACCOUNT: SettingDef = SettingDef {
    id: SettingId::DeepSeekAccountModelTimeout,
    category: SettingCategory::Providers,
    provider: "DeepSeek · Account",
    short_provider: "Account",
    name: "Model discovery timeout",
    description: DESCRIPTION,
    kind: ValueKind::Milliseconds,
    presets: TIMEOUT_PRESETS,
};

pub fn definition(id: SettingId) -> &'static SettingDef {
    match id {
        SettingId::ActiveSubagents => &ACTIVE_SUBAGENTS,
        SettingId::DeepSeekApiKeyModelTimeout => &DEEPSEEK_API_KEY,
        SettingId::DeepSeekAccountModelTimeout => &DEEPSEEK_ACCOUNT,
    }
}

/// Where the effective value came from, as projected by the bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingSource {
    Default,
    Inherited,
    User,
    External,
    /// Configuration-source detection failed; do not pretend this is Default.
    Unknown,
}

impl SettingSource {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "default" => Some(Self::Default),
            "inherited" => Some(Self::Inherited),
            "user" => Some(Self::User),
            "external" => Some(Self::External),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Inherited => "Inherited",
            Self::User => "Custom",
            Self::External => "External",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseSource {
    Default,
    Inherited,
    /// The inherited layer could not be inspected; base origin is unknown.
    Unknown,
}

impl BaseSource {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "default" => Some(Self::Default),
            "inherited" => Some(Self::Inherited),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Harness default",
            Self::Inherited => "inherited value",
            Self::Unknown => "source unknown",
        }
    }
}

/// Effective value, source and revision of one active reviewed setting.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingView {
    pub id: SettingId,
    pub value: f64,
    /// The value without the profile override (Harness default or inherited).
    pub base_value: f64,
    pub base_source: BaseSource,
    pub source: SettingSource,
    pub revision: u64,
    pub editable: bool,
    pub reason: Option<String>,
}

impl SettingView {
    /// Reset unsets the profile override; inherited/default values have none.
    pub fn reset_allowed(&self) -> bool {
        self.editable && self.source == SettingSource::User
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SettingsSnapshot {
    pub capable: bool,
    pub reason: Option<String>,
    pub settings: Vec<SettingView>,
    /// `None` when this profile cannot give subagents their own model.
    pub subagents: Option<SubagentModels>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SettingsError {
    pub message: String,
    /// A write may have reached Harness; refresh rather than assuming failure.
    pub unconfirmed: bool,
}

impl SettingsError {
    pub fn confirmed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unconfirmed: false,
        }
    }

    pub fn unconfirmed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unconfirmed: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsAction {
    Set(f64),
    Reset,
}

/// One frontend request through the bridge. Setting ids are typed; paths and
/// provider configuration never leave the bridge allowlist.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsCall {
    List,
    Update {
        id: SettingId,
        action: SettingsAction,
        revision: u64,
    },
    /// Replaces the models subagents may run on, and their default.
    Subagents {
        allowed: Vec<ModelRoute>,
        default: Option<ModelRoute>,
        revision: String,
    },
}

impl SettingsCall {
    pub fn writes(&self) -> bool {
        matches!(self, Self::Update { .. } | Self::Subagents { .. })
    }

    pub fn request(&self) -> (&'static str, Value) {
        match self {
            Self::List => ("settings/describe", json!({})),
            Self::Update {
                id,
                action: SettingsAction::Set(value),
                revision,
            } => (
                "settings/update",
                json!({
                    "id": id.wire(),
                    "action": "set",
                    "value": value,
                    "revision": revision,
                }),
            ),
            Self::Update {
                id,
                action: SettingsAction::Reset,
                revision,
            } => (
                "settings/update",
                json!({
                    "id": id.wire(),
                    "action": "reset",
                    "revision": revision,
                }),
            ),
            Self::Subagents {
                allowed,
                default,
                revision,
            } => (
                "settings/subagents",
                subagents::request(allowed, default.as_ref(), revision),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsOutcome {
    Updated {
        setting: Option<SettingView>,
    },
    Unchanged {
        setting: SettingView,
    },
    Conflict {
        revision: Option<u64>,
        setting: Option<SettingView>,
    },
    ReadOnly {
        reason: String,
        setting: Option<SettingView>,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsReply {
    Snapshot(SettingsSnapshot),
    Outcome(SettingsOutcome),
    Subagents(SubagentOutcome),
}

/// Exact display of an existing timeout, without rounding. Integer values get
/// thousands separators; fractional values retain every significant digit.
pub fn format_ms(value: f64) -> String {
    if !value.is_finite() {
        return "—".into();
    }
    let text = value.to_string();
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text.as_str(), None),
    };
    let (sign, digits) = match whole.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", whole),
    };
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    match fraction {
        Some(fraction) => format!("{sign}{grouped}.{fraction} ms"),
        None => format!("{sign}{grouped} ms"),
    }
}

fn valid_revision(value: u64) -> bool {
    value < (1_u64 << 53)
}

fn bounded_reason(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(|text| text.chars().take(512).collect::<String>())
        .filter(|text| !text.is_empty())
}

fn optional_reason(value: Option<&Value>) -> Option<String> {
    value.and_then(bounded_reason)
}

fn parse_view(value: &Value) -> Result<SettingView, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "setting view is not an object".to_owned())?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .and_then(SettingId::from_wire)
        .ok_or_else(|| "setting view has an unknown id".to_owned())?;
    let kind = definition(id).kind;
    let value = object
        .get("value")
        .and_then(Value::as_f64)
        .filter(|value| kind.valid(*value))
        .ok_or_else(|| "setting view has an invalid value".to_owned())?;
    let base_value = object
        .get("baseValue")
        .and_then(Value::as_f64)
        .filter(|value| kind.valid(*value))
        .ok_or_else(|| "setting view has an invalid base value".to_owned())?;
    let base_source = object
        .get("baseSource")
        .and_then(Value::as_str)
        .and_then(BaseSource::parse)
        .ok_or_else(|| "setting view has an invalid base source".to_owned())?;
    let source = object
        .get("source")
        .and_then(Value::as_str)
        .and_then(SettingSource::parse)
        .ok_or_else(|| "setting view has an invalid source".to_owned())?;
    let revision = object
        .get("revision")
        .and_then(Value::as_u64)
        .filter(|revision| valid_revision(*revision))
        .ok_or_else(|| "setting view has an invalid revision".to_owned())?;
    let editable = object
        .get("editable")
        .and_then(Value::as_bool)
        .ok_or_else(|| "setting view has no editable flag".to_owned())?;
    let reason = optional_reason(object.get("reason"));
    Ok(SettingView {
        id,
        value,
        base_value,
        base_source,
        source,
        revision,
        editable,
        reason,
    })
}

fn parse_snapshot(value: &Value) -> Result<SettingsSnapshot, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "settings snapshot is not an object".to_owned())?;
    let capable = object
        .get("capable")
        .and_then(Value::as_bool)
        .ok_or_else(|| "settings snapshot has no capable flag".to_owned())?;
    let reason = optional_reason(object.get("reason"));
    let list = object
        .get("settings")
        .and_then(Value::as_array)
        .ok_or_else(|| "settings snapshot has no settings list".to_owned())?;
    let mut seen = std::collections::BTreeSet::new();
    let mut settings = Vec::with_capacity(list.len());
    for entry in list {
        let view = parse_view(entry)?;
        if !seen.insert(view.id) {
            return Err("settings snapshot repeats a setting id".into());
        }
        settings.push(view);
    }
    Ok(SettingsSnapshot {
        capable,
        reason,
        settings,
        subagents: subagents::parse_optional(object.get("subagents"))?,
    })
}

fn parse_outcome(requested: SettingId, value: &Value) -> Result<SettingsOutcome, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "settings outcome is not an object".to_owned())?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .and_then(SettingId::from_wire)
        .ok_or_else(|| "settings outcome has an unknown id".to_owned())?;
    if id != requested {
        return Err("settings outcome is for a different setting".into());
    }
    let setting = match object.get("setting") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let view = parse_view(value)?;
            if view.id != requested {
                return Err("settings outcome carries a different setting".into());
            }
            Some(view)
        }
    };
    let revision = match object.get("revision") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|revision| valid_revision(*revision))
                .ok_or_else(|| "settings outcome has an invalid revision".to_owned())?,
        ),
    };
    let reason = || {
        object
            .get("reason")
            .and_then(bounded_reason)
            .ok_or_else(|| "settings outcome has no reason".to_owned())
    };
    match object.get("outcome").and_then(Value::as_str) {
        Some("updated") => Ok(SettingsOutcome::Updated { setting }),
        Some("unchanged") => {
            let setting = setting.ok_or_else(|| "settings outcome has no setting".to_owned())?;
            Ok(SettingsOutcome::Unchanged { setting })
        }
        Some("conflict") => {
            if revision.is_none() && setting.is_none() {
                return Err("settings conflict carries no current state".into());
            }
            Ok(SettingsOutcome::Conflict { revision, setting })
        }
        Some("read-only") => Ok(SettingsOutcome::ReadOnly {
            reason: reason()?,
            setting,
        }),
        Some("unavailable") => Ok(SettingsOutcome::Unavailable { reason: reason()? }),
        _ => Err("settings outcome is not recognized".into()),
    }
}

/// Parse one bridge reply for the request that asked for it. The result is
/// strict: malformed replies become a safe error, never partial state.
pub fn reply(call: &SettingsCall, result: &Value) -> Result<SettingsReply, String> {
    match call {
        SettingsCall::List => parse_snapshot(result).map(SettingsReply::Snapshot),
        SettingsCall::Update { id, .. } => parse_outcome(*id, result).map(SettingsReply::Outcome),
        SettingsCall::Subagents { .. } => {
            subagents::parse_outcome(result).map(SettingsReply::Subagents)
        }
    }
}

/// A short notice for a settings write whose modal was closed before its reply.
/// Returns the notice and whether it is a warning.
pub fn detached_notice(result: &Result<SettingsReply, SettingsError>) -> (&'static str, bool) {
    match result {
        Ok(
            SettingsReply::Outcome(SettingsOutcome::Updated { .. })
            | SettingsReply::Subagents(SubagentOutcome::Updated(_)),
        ) => ("Harness setting updated", false),
        Ok(SettingsReply::Outcome(SettingsOutcome::Unchanged { .. })) => {
            ("Harness setting unchanged", false)
        }
        Ok(
            SettingsReply::Outcome(SettingsOutcome::Conflict { .. })
            | SettingsReply::Subagents(SubagentOutcome::Conflict(_)),
        ) => (
            "Harness setting changed elsewhere; nothing was applied",
            true,
        ),
        Ok(
            SettingsReply::Outcome(SettingsOutcome::ReadOnly { .. })
            | SettingsReply::Subagents(SubagentOutcome::ReadOnly { .. }),
        ) => ("Harness setting is read-only", true),
        Ok(
            SettingsReply::Outcome(SettingsOutcome::Unavailable { .. })
            | SettingsReply::Subagents(SubagentOutcome::Unavailable { .. }),
        ) => ("Harness setting is unavailable", true),
        Ok(SettingsReply::Snapshot(_)) => ("Harness settings refreshed", false),
        Err(error) if error.unconfirmed => (
            "Harness setting change was not confirmed; reopen /settings to check",
            true,
        ),
        Err(_) => ("Harness setting update failed", true),
    }
}

#[cfg(test)]
mod tests;
