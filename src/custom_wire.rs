//! Typed custom-provider requests and replies for the bridge's
//! `providers/custom/*` operations. Harness validates and persists; these
//! types carry only what the editor shows or changes, and never secret values
//! except a typed key on its way to Harness.
use crate::transport::Secret;
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyState {
    pub configured: bool,
    /// Harness could not inspect the reference; it may be set.
    pub unknown: bool,
    pub masked: Option<String>,
    pub source: Option<String>,
}

/// A model's reasoning configuration. `Inherit` leaves the field absent.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Reasoning {
    #[default]
    Inherit,
    Off,
    /// Offered level and its wire spelling (`None` sends nothing).
    Levels(Vec<(String, Option<String>)>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomModel {
    pub id: String,
    pub name: Option<String>,
    pub context_window: Option<u64>,
    pub max_tokens: Option<u64>,
    /// Absent means inherited.
    pub input: Option<Vec<String>>,
    pub reasoning: Reasoning,
    /// Configured fields this editor preserves but does not show.
    pub extra: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomRoute {
    pub provider: String,
    /// Declared by an inherited configuration layer; cannot be removed here.
    pub inherited: bool,
    pub display_name: Option<String>,
    pub base_url: Option<String>,
    pub api: Option<String>,
    pub key_ref: Option<String>,
    /// The reference comes from an inherited layer and cannot be dropped here.
    pub key_ref_inherited: bool,
    pub key: Option<KeyState>,
    pub shared_with: Vec<String>,
    /// Header names only; values never leave Harness.
    pub headers: Vec<String>,
    pub models: Vec<CustomModel>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomCaps {
    pub capable: bool,
    pub reason: Option<String>,
    pub revision: u64,
    pub protocols: Vec<String>,
    pub levels: Vec<String>,
    pub modalities: Vec<String>,
    pub discovery: bool,
    pub route: Option<CustomRoute>,
}

/// What Harness asks the person to confirm. Echoed back unchanged; the bridge
/// re-derives the requirement and compares every bound field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Confirmation {
    pub provider: String,
    pub base_url: Option<String>,
    pub api: Option<String>,
    pub revision: u64,
    pub key_ref: Option<String>,
    /// The stored value behind `key_ref` would reach `base_url`.
    pub expose_ref: bool,
    /// ...only until a typed replacement is stored (or for good if that fails).
    pub interim: bool,
    /// The reference's state could not be inspected.
    pub unknown: bool,
    /// Saved header names that would move to `base_url`.
    pub headers: Vec<String>,
    pub previous_url: Option<String>,
    pub source: Option<String>,
    /// Create would adopt this already-set reference.
    pub reuse: Option<String>,
    /// A typed key would replace this reference other routes share.
    pub overwrite: Option<String>,
    pub shared_with: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Credential {
    Keep,
    None,
    Ref,
}

/// One field change: `None` leaves it untouched, `Some(None)` removes it.
pub type Change<T> = Option<Option<T>>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelPatch {
    pub name: Change<String>,
    pub context_window: Change<u64>,
    pub max_tokens: Change<u64>,
    pub input: Change<Vec<String>>,
    pub reasoning: Option<Reasoning>,
}

impl ModelPatch {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelEdit {
    /// The configured id this entry edits; `None` adds a model.
    pub from: Option<String>,
    pub id: String,
    pub patch: ModelPatch,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SaveRequest {
    pub create: bool,
    pub provider: String,
    pub revision: u64,
    pub display_name: Change<String>,
    pub base_url: Change<String>,
    pub api: Change<String>,
    /// The whole intended list when models changed; `None` leaves them.
    pub models: Option<Vec<ModelEdit>>,
    pub key: Option<Secret>,
    pub credential: Credential,
    /// The reference the editor showed (`Some(None)`: none), checked by Harness.
    pub expect_ref: Option<Option<String>>,
    pub confirmed: Option<Confirmation>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoverRequest {
    pub generation: u64,
    pub provider: Option<String>,
    pub use_saved: bool,
    pub base_url: String,
    pub api: Option<String>,
    pub key: Option<Secret>,
    pub confirmed: Option<Confirmation>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CustomCall {
    Describe {
        provider: Option<String>,
    },
    Save(Box<SaveRequest>),
    Discover(Box<DiscoverRequest>),
    Cancel {
        generation: u64,
    },
    Remove {
        provider: String,
        revision: u64,
    },
    /// `providers/clear-key` bound to the reference the person confirmed.
    ClearKey {
        provider: String,
        expect_ref: String,
        /// The other providers the person was told use it.
        shared_with: Vec<String>,
    },
}

impl CustomCall {
    /// Calls whose reply may arrive after Harness already changed state.
    pub fn writes(&self) -> bool {
        matches!(
            self,
            Self::Save(_) | Self::Remove { .. } | Self::ClearKey { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SaveOutcome {
    Saved {
        settings_applied: bool,
        revision: u64,
        route: Option<CustomRoute>,
        removed_routes: Vec<String>,
    },
    /// Settings were written; the credential was not.
    Partial {
        revision: u64,
        route: Option<CustomRoute>,
        error: String,
        removed_routes: Vec<String>,
    },
    Conflict {
        revision: u64,
    },
    Confirm(Box<Confirmation>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiscoverOutcome {
    Found {
        candidates: Vec<CustomModel>,
        truncated: bool,
        total: u64,
    },
    Cancelled,
    Confirm(Box<Confirmation>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum CustomReply {
    Described(CustomCaps),
    Saved(SaveOutcome),
    Discovered {
        generation: u64,
        outcome: DiscoverOutcome,
    },
    Removed {
        revision: u64,
        key_ref: Option<String>,
        removed_routes: Vec<String>,
    },
    /// A remove refused by revision.
    RemoveConflict {
        revision: u64,
    },
    KeyCleared(String),
    CancelAccepted,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CustomError {
    pub message: String,
    /// The request may have reached Harness: refresh before retrying.
    pub unconfirmed: bool,
}

/// Method and parameters for one call.
pub fn request(call: &CustomCall) -> (&'static str, Value) {
    match call {
        CustomCall::Describe { provider } => (
            "providers/custom/describe",
            provider
                .as_ref()
                .map_or_else(|| json!({}), |provider| json!({ "provider": provider })),
        ),
        CustomCall::Save(save) => ("providers/custom/save", save_params(save)),
        CustomCall::Discover(discover) => {
            let mut params = json!({
                "generation": discover.generation,
                "baseURL": discover.base_url,
                "useSaved": discover.use_saved,
            });
            put(
                &mut params,
                "provider",
                discover.provider.clone().map(Value::from),
            );
            put(&mut params, "api", discover.api.clone().map(Value::from));
            put(
                &mut params,
                "key",
                discover.key.as_ref().map(|key| Value::from(key.expose())),
            );
            put(
                &mut params,
                "confirmed",
                discover.confirmed.as_ref().map(confirmation_json),
            );
            ("providers/custom/discover", params)
        }
        CustomCall::Cancel { generation } => (
            "providers/custom/cancel",
            json!({ "generation": generation }),
        ),
        CustomCall::Remove { provider, revision } => (
            "providers/custom/remove",
            json!({ "provider": provider, "revision": revision }),
        ),
        CustomCall::ClearKey {
            provider,
            expect_ref,
            shared_with,
        } => (
            "providers/clear-key",
            json!({ "provider": provider, "expectRef": expect_ref, "sharedWith": shared_with }),
        ),
    }
}

fn put(params: &mut Value, key: &str, value: Option<Value>) {
    if let (Some(value), Some(map)) = (value, params.as_object_mut()) {
        map.insert(key.into(), value);
    }
}

fn change<T: Into<Value> + Clone>(map: &mut Map<String, Value>, key: &str, change: &Change<T>) {
    if let Some(value) = change {
        map.insert(key.into(), value.clone().map_or(Value::Null, Into::into));
    }
}

fn reasoning_json(reasoning: &Reasoning) -> Value {
    match reasoning {
        Reasoning::Inherit => Value::Null,
        Reasoning::Off => Value::Bool(false),
        Reasoning::Levels(levels) => Value::Object(
            levels
                .iter()
                .map(|(level, wire)| (level.clone(), wire.clone().map_or(Value::Null, Value::from)))
                .collect(),
        ),
    }
}

fn save_params(save: &SaveRequest) -> Value {
    let mut fields = Map::new();
    change(&mut fields, "displayName", &save.display_name);
    change(&mut fields, "baseURL", &save.base_url);
    change(&mut fields, "api", &save.api);
    let mut params = json!({
        "mode": if save.create { "create" } else { "edit" },
        "provider": save.provider,
        "revision": save.revision,
        "fields": fields,
        "credential": match save.credential {
            Credential::Keep => "keep",
            Credential::None => "none",
            Credential::Ref => "ref",
        },
    });
    put(
        &mut params,
        "models",
        save.models.as_ref().map(|models| {
            models
                .iter()
                .map(|edit| {
                    let mut patch = Map::new();
                    change(&mut patch, "name", &edit.patch.name);
                    change(&mut patch, "contextWindow", &edit.patch.context_window);
                    change(&mut patch, "maxTokens", &edit.patch.max_tokens);
                    change(&mut patch, "input", &edit.patch.input);
                    if let Some(reasoning) = &edit.patch.reasoning {
                        patch.insert("reasoningEfforts".into(), reasoning_json(reasoning));
                    }
                    let mut entry = json!({ "id": edit.id, "patch": patch });
                    put(&mut entry, "from", edit.from.clone().map(Value::from));
                    entry
                })
                .collect::<Vec<_>>()
                .into()
        }),
    );
    put(
        &mut params,
        "key",
        save.key.as_ref().map(|key| Value::from(key.expose())),
    );
    put(
        &mut params,
        "expectRef",
        save.expect_ref
            .as_ref()
            .map(|reference| reference.clone().map_or(Value::Null, Value::from)),
    );
    put(
        &mut params,
        "confirmed",
        save.confirmed.as_ref().map(confirmation_json),
    );
    params
}

fn confirmation_json(confirm: &Confirmation) -> Value {
    let text = |value: &Option<String>| value.clone().map(Value::from);
    let mut value = json!({
        "provider": confirm.provider,
        "revision": confirm.revision,
        "exposeRef": confirm.expose_ref,
        "headers": confirm.headers,
    });
    // Everything displayed goes back: the bridge binds the answer to all of it.
    put(&mut value, "baseURL", text(&confirm.base_url));
    put(&mut value, "api", text(&confirm.api));
    put(&mut value, "previousURL", text(&confirm.previous_url));
    put(&mut value, "ref", text(&confirm.key_ref));
    put(
        &mut value,
        "interim",
        confirm.interim.then_some(Value::Bool(true)),
    );
    put(
        &mut value,
        "unknown",
        confirm.unknown.then_some(Value::Bool(true)),
    );
    put(&mut value, "source", text(&confirm.source));
    put(&mut value, "reuse", text(&confirm.reuse));
    put(&mut value, "overwrite", text(&confirm.overwrite));
    if !confirm.shared_with.is_empty() {
        put(
            &mut value,
            "sharedWith",
            Some(confirm.shared_with.clone().into()),
        );
    }
    value
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn texts(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(text)
        .collect()
}

fn model(value: &Value) -> Option<CustomModel> {
    Some(CustomModel {
        id: text(&value["id"]).filter(|id| !id.is_empty())?,
        name: text(&value["name"]),
        context_window: value["contextWindow"].as_u64(),
        max_tokens: value["maxTokens"].as_u64(),
        input: value["input"].is_array().then(|| texts(&value["input"])),
        reasoning: match &value["reasoningEfforts"] {
            Value::Bool(false) => Reasoning::Off,
            Value::Object(levels) => Reasoning::Levels(
                levels
                    .iter()
                    .map(|(level, wire)| (level.clone(), text(wire)))
                    .collect(),
            ),
            _ => Reasoning::Inherit,
        },
        extra: texts(&value["extra"]),
    })
}

fn route(value: &Value) -> Option<CustomRoute> {
    let models = value["models"].as_array()?;
    let decoded: Vec<_> = models.iter().filter_map(model).collect();
    // Never edit a silently shortened list: a dropped row would read as removed.
    if decoded.len() != models.len() {
        return None;
    }
    Some(CustomRoute {
        provider: text(&value["provider"]).filter(|id| !id.is_empty())?,
        inherited: value["inherited"] == true,
        display_name: text(&value["displayName"]),
        base_url: text(&value["baseURL"]),
        api: text(&value["api"]),
        key_ref: text(&value["keyRef"]),
        key_ref_inherited: value["keyRefInherited"] == true,
        key: value["key"].is_object().then(|| KeyState {
            configured: value["key"]["configured"] == true,
            unknown: value["key"]["unknown"] == true,
            masked: text(&value["key"]["masked"]),
            source: text(&value["key"]["source"]),
        }),
        shared_with: texts(&value["sharedWith"]),
        headers: texts(&value["headers"]),
        models: decoded,
    })
}

fn confirmation(value: &Value) -> Option<Confirmation> {
    Some(Confirmation {
        provider: text(&value["provider"])?,
        base_url: text(&value["baseURL"]),
        api: text(&value["api"]),
        revision: value["revision"].as_u64()?,
        key_ref: text(&value["ref"]),
        expose_ref: value["exposeRef"] == true,
        interim: value["interim"] == true,
        unknown: value["unknown"] == true,
        headers: texts(&value["headers"]),
        previous_url: text(&value["previousURL"]),
        source: text(&value["source"]),
        reuse: text(&value["reuse"]),
        overwrite: text(&value["overwrite"]),
        shared_with: texts(&value["sharedWith"]),
    })
}

fn optional_route(value: &Value) -> Result<Option<CustomRoute>, ()> {
    if value.is_null() {
        Ok(None)
    } else {
        route(value).map(Some).ok_or(())
    }
}

/// Decode a reply; `None` is a malformed payload, never an empty answer.
pub fn reply(call: &CustomCall, result: &Value) -> Option<CustomReply> {
    let removed = || texts(&result["removedRoutes"]);
    match call {
        CustomCall::Describe { provider } => {
            let capable = result["capable"] == true;
            let route = optional_route(&result["route"]).ok()?;
            if capable && provider.is_some() && route.is_none() {
                return None;
            }
            Some(CustomReply::Described(CustomCaps {
                capable,
                reason: text(&result["reason"]),
                revision: if capable {
                    result["revision"].as_u64()?
                } else {
                    0
                },
                protocols: texts(&result["protocols"]),
                levels: texts(&result["levels"]),
                modalities: texts(&result["modalities"]),
                discovery: result["discovery"] == true,
                route,
            }))
        }
        CustomCall::Save(_) => Some(CustomReply::Saved(match result["outcome"].as_str()? {
            "saved" => SaveOutcome::Saved {
                settings_applied: result["settings"] == "applied",
                revision: result["revision"].as_u64()?,
                route: optional_route(&result["route"]).ok()?,
                removed_routes: removed(),
            },
            "partial" => SaveOutcome::Partial {
                revision: result["revision"].as_u64()?,
                route: optional_route(&result["route"]).ok()?,
                error: text(&result["error"]).unwrap_or_default(),
                removed_routes: removed(),
            },
            "conflict" => SaveOutcome::Conflict {
                revision: result["revision"].as_u64()?,
            },
            "needs-confirmation" => {
                SaveOutcome::Confirm(Box::new(confirmation(&result["confirm"])?))
            }
            _ => return None,
        })),
        CustomCall::Discover(request) => {
            let generation = result["generation"].as_u64()?;
            if generation != request.generation {
                return None;
            }
            Some(CustomReply::Discovered {
                generation,
                outcome: match result["outcome"].as_str()? {
                    "ok" => {
                        let rows = result["candidates"].as_array()?;
                        DiscoverOutcome::Found {
                            candidates: rows.iter().filter_map(model).collect(),
                            truncated: result["truncated"] == true,
                            total: result["total"].as_u64().unwrap_or(rows.len() as u64),
                        }
                    }
                    "cancelled" => DiscoverOutcome::Cancelled,
                    "needs-confirmation" => {
                        DiscoverOutcome::Confirm(Box::new(confirmation(&result["confirm"])?))
                    }
                    _ => return None,
                },
            })
        }
        CustomCall::Cancel { .. } => Some(CustomReply::CancelAccepted),
        CustomCall::Remove { .. } => match result["outcome"].as_str()? {
            "removed" => Some(CustomReply::Removed {
                revision: result["revision"].as_u64()?,
                key_ref: text(&result["keyRef"]),
                removed_routes: removed(),
            }),
            "conflict" => Some(CustomReply::RemoveConflict {
                revision: result["revision"].as_u64()?,
            }),
            _ => None,
        },
        CustomCall::ClearKey { .. } => Some(CustomReply::KeyCleared(
            text(&result["message"]).unwrap_or_default(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save() -> SaveRequest {
        SaveRequest {
            create: false,
            provider: "gw".into(),
            revision: 4,
            display_name: Some(Some("Gateway".into())),
            base_url: None,
            api: Some(None),
            models: Some(vec![
                ModelEdit {
                    from: Some("a".into()),
                    id: "a".into(),
                    patch: ModelPatch::default(),
                },
                ModelEdit {
                    from: None,
                    id: "ns/b".into(),
                    patch: ModelPatch {
                        context_window: Some(Some(8000)),
                        name: Some(None),
                        reasoning: Some(Reasoning::Levels(vec![
                            ("off".into(), None),
                            ("high".into(), Some("hi".into())),
                        ])),
                        ..ModelPatch::default()
                    },
                },
            ]),
            key: Some(Secret::new("sk-synthetic".into())),
            credential: Credential::Keep,
            expect_ref: Some(None),
            confirmed: None,
        }
    }

    #[test]
    fn save_sends_only_touched_fields_and_explicit_removals() {
        let (method, params) = request(&CustomCall::Save(Box::new(save())));
        assert_eq!(method, "providers/custom/save");
        assert_eq!(
            params,
            json!({
                "mode": "edit", "provider": "gw", "revision": 4, "credential": "keep",
                "fields": {"displayName": "Gateway", "api": null},
                "models": [
                    {"id": "a", "from": "a", "patch": {}},
                    {"id": "ns/b", "patch": {"name": null, "contextWindow": 8000,
                        "reasoningEfforts": {"off": null, "high": "hi"}}},
                ],
                "key": "sk-synthetic",
                "expectRef": null,
            })
        );
    }

    #[test]
    fn debug_output_never_contains_a_typed_key() {
        let call = CustomCall::Save(Box::new(save()));
        assert!(!format!("{call:?}").contains("sk-synthetic"));
    }

    #[test]
    fn confirmations_round_trip_their_bound_fields() {
        let wire = json!({
            "provider": "gw", "baseURL": "http://new/v1", "api": "openai-completions",
            "revision": 7, "ref": "GW_API_KEY", "exposeRef": true, "interim": true,
            "headers": ["X-Tenant"], "previousURL": "http://old/v1", "source": "stored",
            "overwrite": "GW_API_KEY", "sharedWith": ["twin"],
        });
        let confirm = confirmation(&wire).unwrap();
        assert_eq!(confirm.previous_url.as_deref(), Some("http://old/v1"));
        assert!(confirm.expose_ref && confirm.interim);
        // Every displayed field goes back, so the answer binds what was shown.
        assert_eq!(confirmation_json(&confirm), wire);
    }

    #[test]
    fn a_route_with_an_undecodable_model_is_malformed_not_shortened() {
        let call = CustomCall::Describe {
            provider: Some("gw".into()),
        };
        let reply_with = |models: Value| {
            reply(
                &call,
                &json!({"capable": true, "revision": 1, "route": {"provider": "gw", "models": models}}),
            )
        };
        assert!(reply_with(json!([{"id": "a"}, {"name": "no id"}])).is_none());
        let Some(CustomReply::Described(caps)) =
            reply_with(json!([{"id": "a", "input": [], "reasoningEfforts": false}]))
        else {
            panic!("valid route")
        };
        let model = &caps.route.unwrap().models[0];
        assert_eq!(model.input, Some(vec![]));
        assert_eq!(model.reasoning, Reasoning::Off);
    }

    #[test]
    fn discovery_replies_for_another_generation_are_rejected() {
        let call = CustomCall::Discover(Box::new(DiscoverRequest {
            generation: 3,
            provider: None,
            use_saved: false,
            base_url: "http://x".into(),
            api: None,
            key: None,
            confirmed: None,
        }));
        assert!(
            reply(
                &call,
                &json!({"generation": 2, "outcome": "ok", "candidates": []})
            )
            .is_none()
        );
        assert_eq!(
            reply(
                &call,
                &json!({"generation": 3, "outcome": "ok", "candidates": [{"id": "m"}], "truncated": true, "total": 9})
            ),
            Some(CustomReply::Discovered {
                generation: 3,
                outcome: DiscoverOutcome::Found {
                    candidates: vec![CustomModel {
                        id: "m".into(),
                        ..CustomModel::default()
                    }],
                    truncated: true,
                    total: 9,
                },
            })
        );
    }
}
