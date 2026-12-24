use super::*;

fn view_json(id: SettingId, value: f64, source: &str) -> Value {
    let mut view = json!({
        "id": id.wire(),
        "value": value,
        "baseValue": 5000.0,
        "baseSource": "default",
        "source": source,
        "revision": 3,
        "editable": source != "external",
    });
    if source == "external" {
        view["reason"] = json!("Overridden by a home patch or command-line overlay");
    }
    view
}

#[test]
fn setting_ids_and_presets_are_stable_and_unique() {
    let mut ids = std::collections::BTreeSet::new();
    for id in SettingId::ALL {
        assert!(ids.insert(id.wire()));
        assert_eq!(SettingId::from_wire(id.wire()), Some(id));
        let def = definition(id);
        assert_eq!(def.id, id);
        assert!(!def.provider.is_empty());
        assert!(!def.short_provider.is_empty());
        assert!(def.short_provider.chars().count() <= def.provider.chars().count());
        assert!(!def.description.is_empty());
        let timeout = def.kind == ValueKind::Milliseconds;
        assert_eq!(timeout, def.category == SettingCategory::Providers);
        assert_eq!(timeout, def.presets == TIMEOUT_PRESETS);
        assert!(
            def.presets
                .iter()
                .all(|preset| def.kind.valid(preset.value as f64))
        );
    }
    assert_eq!(
        TIMEOUT_PRESETS
            .iter()
            .map(|preset| preset.value)
            .collect::<Vec<_>>(),
        [300, 500, 750, 1000, 2000]
    );
    assert_eq!(SettingId::from_wire("unknown"), None);
}

#[test]
fn milliseconds_format_exactly_without_rounding() {
    assert_eq!(format_ms(5000.0), "5,000 ms");
    assert_eq!(format_ms(300.0), "300 ms");
    assert_eq!(format_ms(1000.0), "1,000 ms");
    assert_eq!(format_ms(1234.5), "1,234.5 ms");
    assert_eq!(format_ms(0.5), "0.5 ms");
    assert_eq!(format_ms(2_147_483_647.0), "2,147,483,647 ms");
    assert_eq!(format_ms(f64::NAN), "—");
}

#[test]
fn requests_use_allowlisted_methods_and_typed_ids() {
    assert_eq!(
        SettingsCall::List.request(),
        ("settings/describe", json!({}))
    );
    let set = SettingsCall::Update {
        id: SettingId::DeepSeekAccountModelTimeout,
        action: SettingsAction::Set(500.0),
        revision: 7,
    };
    assert!(set.writes());
    assert_eq!(
        set.request(),
        (
            "settings/update",
            json!({
                "id": "deepseek-account.modelsTimeoutMs",
                "action": "set",
                "value": 500.0,
                "revision": 7,
            })
        )
    );
    let reset = SettingsCall::Update {
        id: SettingId::DeepSeekApiKeyModelTimeout,
        action: SettingsAction::Reset,
        revision: 2,
    };
    assert_eq!(
        reset.request(),
        (
            "settings/update",
            json!({
                "id": "deepseek-official.modelsTimeoutMs",
                "action": "reset",
                "revision": 2,
            })
        )
    );
}

#[test]
fn unknown_sources_parse_without_being_labeled_default() {
    for (source, base) in [("unknown", "unknown"), ("user", "unknown")] {
        let mut item = view_json(SettingId::DeepSeekApiKeyModelTimeout, 5000.0, source);
        item["baseSource"] = json!(base);
        let parsed = parse_snapshot(&json!({"capable": true, "settings": [item]})).unwrap();
        let view = &parsed.settings[0];
        assert_eq!(view.base_source, BaseSource::Unknown);
        assert_eq!(view.source, SettingSource::parse(source).unwrap());
        assert_ne!(view.base_source.label(), "Harness default");
        if source == "unknown" {
            assert_eq!(view.source.label(), "Unknown");
            assert_ne!(view.source.label(), "Default");
        }
    }
}

#[test]
fn snapshot_parses_both_routes_and_rejects_malformed_entries() {
    let snapshot = json!({
        "capable": true,
        "settings": [
            view_json(SettingId::DeepSeekApiKeyModelTimeout, 5000.0, "default"),
            view_json(SettingId::DeepSeekAccountModelTimeout, 1234.5, "user"),
        ],
    });
    let parsed = parse_snapshot(&snapshot).unwrap();
    assert!(parsed.capable);
    assert!(parsed.reason.is_none());
    assert_eq!(parsed.settings.len(), 2);
    assert_eq!(parsed.settings[1].value, 1234.5);
    assert!(parsed.settings[1].reset_allowed());
    assert!(!parsed.settings[0].reset_allowed());

    let unavailable = json!({"capable": false, "reason": "not mounted", "settings": []});
    let parsed = parse_snapshot(&unavailable).unwrap();
    assert!(!parsed.capable);
    assert_eq!(parsed.reason.as_deref(), Some("not mounted"));

    let unknown = json!({
        "capable": true,
        "settings": [{"id":"other.modelsTimeoutMs","value":1,"baseValue":1,"baseSource":"default","source":"default","revision":0,"editable":true}],
    });
    assert!(parse_snapshot(&unknown).is_err());
    for (field, value) in [
        ("value", json!("500")),
        ("value", json!(0)),
        ("value", json!(-1)),
        ("value", json!(MAX_TIMEOUT_MS + 1.0)),
        ("value", json!(null)),
        ("baseValue", json!(0)),
        ("source", json!("other")),
        ("baseSource", json!("user")),
        ("revision", json!(-1)),
        ("revision", json!(9_007_199_254_740_992_u64)),
        ("editable", json!("yes")),
    ] {
        let mut item = view_json(SettingId::DeepSeekApiKeyModelTimeout, 500.0, "user");
        item[field] = value;
        let bad = json!({"capable": true, "settings": [item]});
        assert!(parse_snapshot(&bad).is_err(), "{field}");
    }
    let duplicate = json!({
        "capable": true,
        "settings": [
            view_json(SettingId::DeepSeekApiKeyModelTimeout, 500.0, "user"),
            view_json(SettingId::DeepSeekApiKeyModelTimeout, 750.0, "user"),
        ],
    });
    assert!(parse_snapshot(&duplicate).is_err());
}

#[test]
fn outcomes_parse_and_keep_the_request_id_strict() {
    let id = SettingId::DeepSeekApiKeyModelTimeout;
    let call = SettingsCall::Update {
        id,
        action: SettingsAction::Set(500.0),
        revision: 2,
    };
    let updated =
        json!({"outcome": "updated", "id": id.wire(), "setting": view_json(id, 500.0, "user")});
    let parsed = reply(&call, &updated).unwrap();
    assert!(matches!(
        parsed,
        SettingsReply::Outcome(SettingsOutcome::Updated { setting: Some(setting) })
            if setting.value == 500.0
    ));
    let unchanged =
        json!({"outcome": "unchanged", "id": id.wire(), "setting": view_json(id, 500.0, "user")});
    assert!(matches!(
        reply(&call, &unchanged).unwrap(),
        SettingsReply::Outcome(SettingsOutcome::Unchanged { .. })
    ));
    let conflict = json!({"outcome": "conflict", "id": id.wire(), "revision": 4, "setting": view_json(id, 750.0, "user")});
    assert!(matches!(
        reply(&call, &conflict).unwrap(),
        SettingsReply::Outcome(SettingsOutcome::Conflict {
            revision: Some(4),
            setting: Some(_)
        })
    ));
    let read_only = json!({
        "outcome": "read-only",
        "id": id.wire(),
        "reason": "Overridden by a home patch or command-line overlay",
        "setting": view_json(id, 777.0, "external"),
    });
    assert!(matches!(
        reply(&call, &read_only).unwrap(),
        SettingsReply::Outcome(SettingsOutcome::ReadOnly { .. })
    ));
    let unavailable = json!({"outcome": "unavailable", "id": id.wire(), "reason": "not mounted"});
    assert!(matches!(
        reply(&call, &unavailable).unwrap(),
        SettingsReply::Outcome(SettingsOutcome::Unavailable { .. })
    ));

    let wrong_id = json!({
        "outcome": "updated",
        "id": SettingId::DeepSeekAccountModelTimeout.wire(),
    });
    assert!(reply(&call, &wrong_id).is_err());
    let missing_setting = json!({"outcome": "unchanged", "id": id.wire()});
    assert!(reply(&call, &missing_setting).is_err());
    let empty_conflict = json!({"outcome": "conflict", "id": id.wire()});
    assert!(reply(&call, &empty_conflict).is_err());
    let no_reason = json!({"outcome": "unavailable", "id": id.wire()});
    assert!(reply(&call, &no_reason).is_err());
    let bad_value = json!({
        "outcome": "updated",
        "id": id.wire(),
        "setting": view_json(id, 0.0, "user"),
    });
    assert!(reply(&call, &bad_value).is_err());
}

#[test]
fn detached_notices_distinguish_updates_noops_and_failures() {
    let updated = Ok(SettingsReply::Outcome(SettingsOutcome::Updated {
        setting: None,
    }));
    assert_eq!(
        detached_notice(&updated),
        ("Harness setting updated", false)
    );
    let unchanged = Ok(SettingsReply::Outcome(SettingsOutcome::Unchanged {
        setting: SettingView {
            id: SettingId::DeepSeekApiKeyModelTimeout,
            value: 5000.0,
            base_value: 5000.0,
            base_source: BaseSource::Default,
            source: SettingSource::Default,
            revision: 0,
            editable: true,
            reason: None,
        },
    }));
    assert_eq!(
        detached_notice(&unchanged),
        ("Harness setting unchanged", false)
    );
    let conflict = Ok(SettingsReply::Outcome(SettingsOutcome::Conflict {
        revision: Some(1),
        setting: None,
    }));
    assert_eq!(
        detached_notice(&conflict),
        (
            "Harness setting changed elsewhere; nothing was applied",
            true
        )
    );
    let unconfirmed = Err(SettingsError::unconfirmed("lost"));
    assert_eq!(
        detached_notice(&unconfirmed),
        (
            "Harness setting change was not confirmed; reopen /settings to check",
            true
        )
    );
}

#[test]
fn snapshot_reply_is_selected_by_call_kind() {
    let call = SettingsCall::List;
    let snapshot = json!({"capable": true, "settings": []});
    assert!(matches!(
        reply(&call, &snapshot).unwrap(),
        SettingsReply::Snapshot(SettingsSnapshot { capable: true, .. })
    ));
    assert!(reply(&call, &json!({"outcome": "updated"})).is_err());
    assert!(
        reply(
            &SettingsCall::Update {
                id: SettingId::DeepSeekApiKeyModelTimeout,
                action: SettingsAction::Reset,
                revision: 0,
            },
            &snapshot
        )
        .is_err()
    );
}

#[test]
fn subagent_models_round_trip_and_malformed_ones_are_refused() {
    let state = json!({
        "allowed": [{"provider": "cheap", "model": "flash"}],
        "default": {"provider": "cheap", "model": "flash"},
        "revision": "abc", "editable": true,
    });
    let flash = ModelRoute {
        provider: "cheap".into(),
        model: "flash".into(),
    };
    let snapshot = json!({"capable": true, "settings": [], "subagents": state});
    let Ok(SettingsReply::Snapshot(parsed)) = reply(&SettingsCall::List, &snapshot) else {
        panic!("snapshot")
    };
    let models = parsed.subagents.unwrap();
    assert_eq!(models.default, Some(flash.clone()));

    let call = SettingsCall::Subagents {
        allowed: vec![flash],
        default: None,
        revision: models.revision,
    };
    assert!(call.writes());
    assert_eq!(
        call.request(),
        (
            "settings/subagents",
            json!({
                "allowed": [{"provider": "cheap", "model": "flash"}],
                "default": null, "revision": "abc",
            })
        )
    );
    let updated = json!({"outcome": "updated", "subagents": state});
    assert!(matches!(
        reply(&call, &updated),
        Ok(SettingsReply::Subagents(SubagentOutcome::Updated(_)))
    ));
    for bad in [
        json!({"outcome": "updated"}),
        json!({"outcome": "read-only"}),
        json!({"outcome": "updated", "subagents": {"allowed": [{"provider": "x"}]}}),
        json!({"outcome": "other", "subagents": state}),
    ] {
        assert!(reply(&call, &bad).is_err(), "{bad}");
    }
}

#[test]
fn active_subagents_are_whole_numbers_with_a_warning_for_many() {
    let kind = definition(SettingId::ActiveSubagents).kind;
    assert_eq!(kind.format(16.0), "16 at once");
    for refused in [0.0, -1.0, 1.5, f64::NAN, f64::INFINITY] {
        let item = view_json(SettingId::ActiveSubagents, refused, "user");
        assert!(parse_view(&item).is_err(), "{refused}");
    }
    let mut item = view_json(SettingId::ActiveSubagents, 1.0, "user");
    item["baseValue"] = json!(8);
    assert_eq!(parse_view(&item).unwrap().value, 1.0);
    item["baseValue"] = json!(8.5);
    assert!(parse_view(&item).is_err());

    assert_eq!(kind.warning(32.0), None);
    assert!(kind.warning(33.0).is_some());
    // A timeout of the same size is nothing to warn about.
    assert_eq!(ValueKind::Milliseconds.warning(2000.0), None);
}
