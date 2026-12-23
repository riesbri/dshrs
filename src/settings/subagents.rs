//! Which models a subagent may run on: the one reviewed setting that is a list
//! of routes rather than a number.
use super::{bounded_reason, optional_reason};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelRoute {
    pub provider: String,
    pub model: String,
}

impl ModelRoute {
    fn parse(value: &Value) -> Result<Self, String> {
        let part = |name| {
            value
                .get(name)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("subagent model has no {name}"))
        };
        Ok(Self {
            provider: part("provider")?,
            model: part("model")?,
        })
    }

    fn wire(&self) -> Value {
        json!({"provider": self.provider, "model": self.model})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubagentModels {
    /// What the main agent may pick from; empty leaves every subagent on the
    /// main session's model.
    pub allowed: Vec<ModelRoute>,
    /// Used when a subagent is started without naming a model; `None` is the
    /// main session's model.
    pub default: Option<ModelRoute>,
    /// Opaque; names the state a write replaces.
    pub revision: String,
    pub editable: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SubagentOutcome {
    Updated(SubagentModels),
    Conflict(SubagentModels),
    ReadOnly {
        reason: String,
        models: Option<SubagentModels>,
    },
    Unavailable {
        reason: String,
    },
}

pub(super) fn request(
    allowed: &[ModelRoute],
    default: Option<&ModelRoute>,
    revision: &str,
) -> Value {
    json!({
        "allowed": allowed.iter().map(ModelRoute::wire).collect::<Vec<_>>(),
        "default": default.map(ModelRoute::wire),
        "revision": revision,
    })
}

fn parse(value: &Value) -> Result<SubagentModels, String> {
    Ok(SubagentModels {
        allowed: value
            .get("allowed")
            .and_then(Value::as_array)
            .ok_or_else(|| "subagent models have no list".to_owned())?
            .iter()
            .map(ModelRoute::parse)
            .collect::<Result<_, _>>()?,
        default: match value.get("default") {
            None | Some(Value::Null) => None,
            Some(route) => Some(ModelRoute::parse(route)?),
        },
        revision: value
            .get("revision")
            .and_then(Value::as_str)
            .ok_or_else(|| "subagent models have no revision".to_owned())?
            .to_owned(),
        editable: value
            .get("editable")
            .and_then(Value::as_bool)
            .ok_or_else(|| "subagent models have no editable flag".to_owned())?,
        reason: optional_reason(value.get("reason")),
    })
}

pub(super) fn parse_optional(value: Option<&Value>) -> Result<Option<SubagentModels>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => parse(value).map(Some),
    }
}

pub(super) fn parse_outcome(value: &Value) -> Result<SubagentOutcome, String> {
    let models = parse_optional(value.get("subagents"))?;
    let required = |models: Option<SubagentModels>| {
        models.ok_or_else(|| "subagent models outcome carries no state".to_owned())
    };
    let reason = || {
        value
            .get("reason")
            .and_then(bounded_reason)
            .ok_or_else(|| "subagent models outcome has no reason".to_owned())
    };
    match value.get("outcome").and_then(Value::as_str) {
        Some("updated") => required(models).map(SubagentOutcome::Updated),
        Some("conflict") => required(models).map(SubagentOutcome::Conflict),
        Some("read-only") => Ok(SubagentOutcome::ReadOnly {
            reason: reason()?,
            models,
        }),
        Some("unavailable") => Ok(SubagentOutcome::Unavailable { reason: reason()? }),
        _ => Err("subagent models outcome is not recognized".into()),
    }
}
