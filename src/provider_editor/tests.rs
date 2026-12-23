use super::*;
use crate::custom_wire::KeyState;
use crate::theme;
use ratatui::{Terminal, backend::TestBackend};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn type_text(editor: &mut ProviderEditor, text: &str) {
    for ch in text.chars() {
        editor.key(key(KeyCode::Char(ch)));
    }
}

fn caps(route: Option<CustomRoute>) -> CustomCaps {
    CustomCaps {
        capable: true,
        reason: None,
        revision: 5,
        protocols: vec!["openai-completions".into(), "anthropic-messages".into()],
        levels: vec!["off".into(), "low".into(), "high".into()],
        modalities: vec!["text".into(), "image".into()],
        discovery: true,
        route,
    }
}

fn route() -> CustomRoute {
    CustomRoute {
        provider: "gw".into(),
        inherited: false,
        display_name: Some("Gateway".into()),
        base_url: Some("http://gw/v1".into()),
        api: Some("openai-completions".into()),
        key_ref: Some("GW_API_KEY".into()),
        key_ref_inherited: false,
        key: Some(KeyState {
            configured: true,
            unknown: false,
            masked: None,
            source: Some("stored".into()),
        }),
        shared_with: vec![],
        headers: vec!["X-Tenant".into()],
        models: vec![
            CustomModel {
                id: "ns/a".into(),
                context_window: Some(200_000),
                extra: vec!["compat".into()],
                ..CustomModel::default()
            },
            CustomModel {
                id: "ns/b".into(),
                name: Some("B".into()),
                ..CustomModel::default()
            },
        ],
    }
}

fn route_with(ids: &[&str]) -> CustomRoute {
    let mut route = route();
    route.models = ids
        .iter()
        .map(|id| CustomModel {
            id: (*id).into(),
            ..CustomModel::default()
        })
        .collect();
    route
}

/// Opens and loads an editor; returns it with the describe id consumed.
fn loaded(route: Option<CustomRoute>) -> ProviderEditor {
    let provider = route.as_ref().map(|r| r.provider.clone());
    let (mut editor, step) = ProviderEditor::open(provider.as_deref());
    let Step::Send(calls) = step else {
        panic!("describe")
    };
    assert_eq!(calls.len(), 1);
    let (id, CustomCall::Describe { provider: asked }) = &calls[0] else {
        panic!("describe call")
    };
    assert_eq!(asked, &provider);
    let reply = editor.apply(*id, Ok(CustomReply::Described(caps(route))));
    assert_eq!(reply, Step::Stay);
    editor
}

fn sent_save(step: Step) -> (u64, SaveRequest) {
    let Step::Send(mut calls) = step else {
        panic!("expected a send, got {step:?}")
    };
    let (id, CustomCall::Save(save)) = calls.remove(0) else {
        panic!("save")
    };
    (id, *save)
}

fn focus(editor: &mut ProviderEditor, row: Row) {
    editor.focus = editor
        .rows()
        .iter()
        .position(|r| *r == row)
        .expect("row offered");
}

/// Fetch and open discovery with a synthetic candidate list.
fn discovery(editor: &mut ProviderEditor, ids: &[&str], truncated: bool, total: u64) {
    focus(editor, Row::Fetch);
    let Step::Send(calls) = editor.key(key(KeyCode::Enter)) else {
        panic!("fetch")
    };
    let (id, CustomCall::Discover(request)) = &calls[0] else {
        panic!("discover")
    };
    let generation = request.generation;
    editor.apply(
        *id,
        Ok(CustomReply::Discovered {
            generation,
            outcome: DiscoverOutcome::Found {
                candidates: ids
                    .iter()
                    .map(|id| CustomModel {
                        id: (*id).into(),
                        context_window: Some(64_000),
                        ..CustomModel::default()
                    })
                    .collect(),
                truncated,
                total,
            },
        }),
    );
    assert!(editor.discover.is_some(), "discovery opened");
}

#[test]
fn create_sends_the_draft_and_closes_only_on_acknowledgement() {
    let mut editor = loaded(None);
    assert!(!editor.dirty());
    assert_eq!(editor.focused(), Row::Id);
    type_text(&mut editor, "route-1");
    editor.key(key(KeyCode::Tab));
    type_text(&mut editor, "Route One");
    editor.key(key(KeyCode::Tab));
    editor.paste("http://local:8080/v1\n");
    editor.key(key(KeyCode::Tab));
    editor.key(key(KeyCode::Right));
    assert_eq!(editor.api(), Some("anthropic-messages"));
    focus(&mut editor, Row::AddModel);
    editor.key(key(KeyCode::Enter));
    type_text(&mut editor, "vendor/model-a");
    for _ in 0..2 {
        editor.key(key(KeyCode::Tab));
    }
    type_text(&mut editor, "128_000");
    for _ in 0..3 {
        editor.key(key(KeyCode::Tab));
    }
    type_text(&mut editor, "low,high=hi");
    editor.key(key(KeyCode::Tab));
    editor.key(key(KeyCode::Enter));
    assert!(editor.form.is_none());
    assert!(editor.dirty());

    let (id, save) = sent_save(editor.key(ctrl('s')));
    assert!(save.create);
    assert_eq!(save.provider, "route-1");
    assert_eq!(save.revision, 5);
    assert_eq!(save.display_name, Some(Some("Route One".into())));
    assert_eq!(save.base_url, Some(Some("http://local:8080/v1".into())));
    assert_eq!(save.api, Some(Some("anthropic-messages".into())));
    assert_eq!(save.credential, Credential::None);
    assert_eq!(save.key, None);
    let models = save.models.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].from, None);
    assert_eq!(models[0].patch.context_window, Some(Some(128_000)));
    assert_eq!(
        models[0].patch.reasoning,
        Some(Reasoning::Levels(vec![
            ("low".into(), Some("low".into())),
            ("high".into(), Some("hi".into())),
        ]))
    );
    // Closing while the write is pending is refused, so its outcome is seen.
    assert_eq!(editor.key(key(KeyCode::Esc)), Step::Stay);
    editor.ask = None;
    assert_eq!(
        editor.apply(id + 1000, Ok(CustomReply::CancelAccepted)),
        Step::Stay
    );
    let done = editor.apply(
        id,
        Ok(CustomReply::Saved(SaveOutcome::Saved {
            settings_applied: true,
            revision: 6,
            route: None,
            removed_routes: vec![],
        })),
    );
    assert_eq!(
        done,
        Step::Done(Outcome {
            message: "route-1: custom provider added".into(),
            removed_routes: vec![],
        })
    );
}

#[test]
fn unchanged_drafts_close_at_once_and_changed_drafts_ask() {
    let mut editor = loaded(Some(route()));
    assert!(!editor.dirty());
    assert_eq!(editor.key(ctrl('s')), Step::Stay, "nothing to save");
    assert_eq!(editor.key(key(KeyCode::Esc)), Step::Close);

    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Name);
    type_text(&mut editor, "!");
    assert!(editor.dirty());
    editor.key(key(KeyCode::Esc));
    assert!(matches!(editor.ask, Some((Ask::Discard, false))));
    // The default answer keeps the draft.
    assert_eq!(editor.key(key(KeyCode::Enter)), Step::Stay);
    assert_eq!(editor.name.text(), "Gateway!");
    editor.key(key(KeyCode::Esc));
    editor.key(key(KeyCode::Right));
    assert_eq!(editor.key(key(KeyCode::Enter)), Step::Close);
}

#[test]
fn left_and_right_move_focus_only_between_cancel_and_save() {
    for create in [true, false] {
        let mut editor = loaded((!create).then(route));
        focus(&mut editor, Row::Cancel);
        assert_eq!(editor.key(key(KeyCode::Right)), Step::Stay);
        assert_eq!(editor.focused(), Row::Save, "cancel -> save");
        assert_eq!(editor.key(key(KeyCode::Right)), Step::Stay);
        assert_eq!(editor.focused(), Row::Save, "outer right edge is a no-op");
        assert_eq!(editor.key(key(KeyCode::Left)), Step::Stay);
        assert_eq!(editor.focused(), Row::Cancel, "save -> cancel");
        assert_eq!(editor.key(key(KeyCode::Left)), Step::Stay);
        assert_eq!(editor.focused(), Row::Cancel, "outer left edge is a no-op");
        assert!(editor.ask.is_none());
        assert!(editor.pending.is_none());
        assert!(editor.discovery.is_none());

        // Left/right elsewhere keep their existing meaning.
        focus(&mut editor, Row::Name);
        editor.key(key(KeyCode::Right));
        editor.key(key(KeyCode::Left));
        assert_eq!(editor.focused(), Row::Name);
        assert!(editor.ask.is_none());
    }

    // Enter is unchanged: Cancel asks before discarding a dirty draft.
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Name);
    type_text(&mut editor, "!");
    focus(&mut editor, Row::Cancel);
    editor.key(key(KeyCode::Right));
    assert_eq!(editor.focused(), Row::Save);
    editor.key(key(KeyCode::Left));
    editor.key(key(KeyCode::Enter));
    assert!(matches!(editor.ask, Some((Ask::Discard, false))));
}

#[test]
fn footer_selection_styling_survives_navigation_and_a_blocked_save() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let mut editor = loaded(Some(route()));
        focus(&mut editor, Row::Cancel);
        let buffer = rendered(&mut editor, 80, 30);
        let (cancel_y, cancel_x) = at(&buffer, 80, 30, " Cancel ");
        let (save_y, save_x) = at(&buffer, 80, 30, " Save provider ");
        assert_eq!(buffer[(cancel_x, cancel_y)].fg, t.accent);
        assert_eq!(buffer[(save_x, save_y)].fg, t.text, "unfocused save");

        editor.key(key(KeyCode::Right));
        let buffer = rendered(&mut editor, 80, 30);
        let (cancel_y, cancel_x) = at(&buffer, 80, 30, " Cancel ");
        let (save_y, save_x) = at(&buffer, 80, 30, " Save provider ");
        assert_eq!(buffer[(cancel_x, cancel_y)].fg, t.text, "cancel released");
        assert_eq!(buffer[(save_x, save_y)].fg, t.accent, "save selected");
        assert_eq!(buffer[(save_x, save_y)].bg, t.band);

        // A blocked save still reads as selected, keeps its reason and
        // cannot be activated by navigation.
        editor.set_gate(Some("A turn is running".into()));
        let buffer = rendered(&mut editor, 80, 30);
        let (save_y, save_x) = at(&buffer, 80, 30, " Save provider ");
        assert_eq!(buffer[(save_x, save_y)].fg, t.accent);
        assert_eq!(editor.focused(), Row::Save);
        assert_eq!(editor.key(key(KeyCode::Enter)), Step::Stay);
        assert_eq!(editor.focused(), Row::Save);
        assert_eq!(editor.status.as_ref().unwrap().0, "A turn is running");
        assert!(screen(&mut editor, 80, 30).contains("A turn is running"));

        // Unfocused, a blocked save is dimmed rather than merely plain.
        editor.key(key(KeyCode::Left));
        let buffer = rendered(&mut editor, 80, 30);
        let (save_y, save_x) = at(&buffer, 80, 30, " Save provider ");
        assert_eq!(buffer[(save_x, save_y)].fg, t.muted);
    });
}

#[test]
fn edits_send_only_changed_fields_and_preserve_model_identity() {
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Model(1));
    editor.key(key(KeyCode::Enter));
    editor.key(key(KeyCode::Tab));
    editor.key(key(KeyCode::Backspace));
    type_text(&mut editor, "Bee");
    for _ in 0..6 {
        editor.key(key(KeyCode::Tab));
    }
    editor.key(key(KeyCode::Enter));
    let (_, save) = sent_save(editor.key(ctrl('s')));
    assert!(!save.create);
    assert_eq!(save.display_name, None);
    assert_eq!(save.base_url, None);
    assert_eq!(save.api, None);
    assert_eq!(save.credential, Credential::Keep);
    assert_eq!(save.expect_ref, Some(Some("GW_API_KEY".into())));
    let models = save.models.unwrap();
    assert_eq!(models[0].from.as_deref(), Some("ns/a"));
    assert!(
        models[0].patch.is_empty(),
        "untouched model, untouched compat"
    );
    assert_eq!(models[1].patch.name, Some(Some("Bee".into())));
    assert_eq!(models[1].patch.context_window, None);

    // Removing a model sends the list without it.
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Model(0));
    editor.key(key(KeyCode::Delete));
    let (_, save) = sent_save(editor.key(ctrl('s')));
    let models = save.models.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "ns/b");
}

#[test]
fn writes_wait_for_the_app_gate_and_an_unconfirmed_outcome() {
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Name);
    type_text(&mut editor, "2");
    editor.set_gate(Some("A turn is running".into()));
    assert_eq!(editor.key(ctrl('s')), Step::Stay);
    assert_eq!(editor.status.as_ref().unwrap().0, "A turn is running");
    assert_eq!(editor.name.text(), "Gateway2", "draft kept");
    editor.set_gate(None);
    let (id, _) = sent_save(editor.key(ctrl('s')));
    editor.apply(
        id,
        Err(CustomError {
            message: "Timed out".into(),
            unconfirmed: true,
        }),
    );
    assert_eq!(editor.key(ctrl('s')), Step::Stay);
    assert!(editor.status.as_ref().unwrap().0.contains("F5"));
    let Step::Send(calls) = editor.key(key(KeyCode::F(5))) else {
        panic!("reload")
    };
    assert!(matches!(calls[0].1, CustomCall::Describe { .. }));
    editor.apply(calls[0].0, Ok(CustomReply::Described(caps(Some(route())))));
    assert!(!editor.unconfirmed);
    assert_eq!(editor.name.text(), "Gateway", "reload replaces the draft");
}

#[test]
fn conflicts_keep_the_draft_and_partial_writes_retry_only_the_key() {
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Name);
    type_text(&mut editor, "X");
    let (id, _) = sent_save(editor.key(ctrl('s')));
    editor.apply(
        id,
        Ok(CustomReply::Saved(SaveOutcome::Conflict { revision: 9 })),
    );
    assert_eq!(editor.name.text(), "GatewayX");
    assert!(
        editor
            .status
            .as_ref()
            .unwrap()
            .0
            .contains("changed elsewhere")
    );

    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Key);
    editor.key(key(KeyCode::Right));
    assert_eq!(editor.key_choice, KeyChoice::Typed);
    editor.paste("sk-synthetic-retry");
    let (id, save) = sent_save(editor.key(ctrl('s')));
    assert_eq!(save.key.as_ref().unwrap().expose(), "sk-synthetic-retry");
    let mut saved = route();
    saved.display_name = Some("Saved".into());
    editor.apply(
        id,
        Ok(CustomReply::Saved(SaveOutcome::Partial {
            revision: 6,
            route: Some(saved),
            error: "disk full".into(),
            removed_routes: vec![],
        })),
    );
    assert_eq!(
        editor.name.text(),
        "Saved",
        "continues from what Harness has"
    );
    let (_, retry) = sent_save(editor.key(ctrl('s')));
    assert_eq!(retry.revision, 6);
    assert_eq!(retry.display_name, None);
    assert_eq!(retry.models, None);
    assert_eq!(retry.key.unwrap().expose(), "sk-synthetic-retry");
    assert_eq!(retry.expect_ref, Some(Some("GW_API_KEY".into())));
}

#[test]
fn harness_confirmations_are_explicit_and_single_use() {
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Url);
    type_text(&mut editor, "2");
    let (id, _) = sent_save(editor.key(ctrl('s')));
    let confirm = Confirmation {
        provider: "gw".into(),
        base_url: Some("http://gw/v12".into()),
        revision: 5,
        key_ref: Some("GW_API_KEY".into()),
        expose_ref: true,
        headers: vec!["X-Tenant".into()],
        previous_url: Some("http://gw/v1".into()),
        ..Confirmation::default()
    };
    editor.apply(
        id,
        Ok(CustomReply::Saved(SaveOutcome::Confirm(Box::new(
            confirm.clone(),
        )))),
    );
    let text = editor.ask_text(&editor.ask.as_ref().unwrap().0).join("\n");
    assert!(text.contains("From: http://gw/v1") && text.contains("To:   http://gw/v12"));
    assert!(text.contains("GW_API_KEY") && text.contains("X-Tenant"));
    // Default is no: nothing is sent.
    assert_eq!(editor.key(key(KeyCode::Enter)), Step::Stay);
    assert!(
        editor
            .status
            .as_ref()
            .unwrap()
            .0
            .contains("nothing was sent")
    );
    let (id, again) = sent_save(editor.key(ctrl('s')));
    assert_eq!(again.confirmed, None, "a refusal is not remembered");
    editor.apply(
        id,
        Ok(CustomReply::Saved(SaveOutcome::Confirm(Box::new(
            confirm.clone(),
        )))),
    );
    editor.key(key(KeyCode::Right));
    let (_, confirmed) = sent_save(editor.key(key(KeyCode::Enter)));
    assert_eq!(confirmed.confirmed, Some(confirm));
}

#[test]
fn overlapping_approvals_are_one_question_and_one_answer() {
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Url);
    type_text(&mut editor, "2");
    focus(&mut editor, Row::Key);
    editor.key(key(KeyCode::Right));
    editor.paste("sk-synthetic-new");
    let (id, _) = sent_save(editor.key(ctrl('s')));
    let confirm = Confirmation {
        provider: "gw".into(),
        base_url: Some("http://gw/v12".into()),
        api: Some("openai-completions".into()),
        revision: 5,
        key_ref: Some("GW_API_KEY".into()),
        expose_ref: true,
        interim: true,
        headers: vec!["X-Tenant".into()],
        previous_url: Some("http://gw/v1".into()),
        source: Some("stored".into()),
        overwrite: Some("GW_API_KEY".into()),
        shared_with: vec!["twin".into()],
        ..Confirmation::default()
    };
    editor.apply(
        id,
        Ok(CustomReply::Saved(SaveOutcome::Confirm(Box::new(
            confirm.clone(),
        )))),
    );
    let text = editor.ask_text(&editor.ask.as_ref().unwrap().0).join("\n");
    for part in [
        "From: http://gw/v1",
        "until the new key is stored, or for good if storing it fails",
        "Saved headers sent there: X-Tenant",
        "replaces GW_API_KEY for twin too",
    ] {
        assert!(text.contains(part), "missing {part:?} in:\n{text}");
    }
    editor.key(key(KeyCode::Right));
    let (id, save) = sent_save(editor.key(key(KeyCode::Enter)));
    assert_eq!(save.confirmed, Some(confirm));
    assert_eq!(save.key.unwrap().expose(), "sk-synthetic-new");
    let done = editor.apply(
        id,
        Ok(CustomReply::Saved(SaveOutcome::Saved {
            settings_applied: true,
            revision: 6,
            route: None,
            removed_routes: vec![],
        })),
    );
    assert!(
        matches!(done, Step::Done(_)),
        "one approval completes the save"
    );
}

#[test]
fn an_inherited_key_reference_cannot_be_set_to_none() {
    let mut inherited = route();
    inherited.key_ref_inherited = true;
    let mut editor = loaded(Some(inherited));
    focus(&mut editor, Row::Key);
    let mut seen = vec![editor.key_choice];
    for _ in 0..4 {
        editor.key(key(KeyCode::Right));
        if editor.key_choice == KeyChoice::Typed {
            editor.key(key(KeyCode::Backspace));
        }
        seen.push(editor.key_choice);
    }
    assert!(!seen.contains(&KeyChoice::None), "{seen:?}");
}

#[test]
fn an_uninspectable_key_reads_as_unknown_not_missing() {
    let mut uncertain = route();
    uncertain.key = Some(KeyState {
        configured: false,
        unknown: true,
        ..KeyState::default()
    });
    let mut editor = loaded(Some(uncertain));
    let shown = screen(&mut editor, 100, 30);
    assert!(shown.contains("GW_API_KEY (state unknown)"), "{shown}");
    assert!(!shown.contains("not set"));
}

#[test]
fn discovery_is_explicit_bounded_and_ignores_stale_generations() {
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Fetch);
    let Step::Send(calls) = editor.key(key(KeyCode::Enter)) else {
        panic!("fetch")
    };
    let (first, CustomCall::Discover(request)) = &calls[0] else {
        panic!("discover")
    };
    assert!(request.use_saved);
    assert_eq!(request.provider.as_deref(), Some("gw"));
    let stale = request.generation;
    // Editing the endpoint retires it; its late answer is ignored.
    focus(&mut editor, Row::Url);
    let Step::Send(cancel) = editor.key(key(KeyCode::Char('x'))) else {
        panic!("cancel")
    };
    assert_eq!(cancel[0].1, CustomCall::Cancel { generation: stale });
    let found = |generation, ids: &[&str]| {
        Ok(CustomReply::Discovered {
            generation,
            outcome: DiscoverOutcome::Found {
                candidates: ids
                    .iter()
                    .map(|id| CustomModel {
                        id: (*id).into(),
                        context_window: Some(64_000),
                        ..CustomModel::default()
                    })
                    .collect(),
                truncated: false,
                total: ids.len() as u64,
            },
        })
    };
    assert_eq!(editor.apply(*first, found(stale, &["ns/z"])), Step::Stay);
    assert!(editor.discover.is_none());

    focus(&mut editor, Row::Fetch);
    let Step::Send(calls) = editor.key(key(KeyCode::Enter)) else {
        panic!("fetch")
    };
    let (id, CustomCall::Discover(request)) = &calls[0] else {
        panic!("discover")
    };
    editor.apply(*id, found(request.generation, &["ns/a", "ns/new"]));
    let discover = editor.discover.as_ref().expect("candidates shown");
    assert_eq!(
        discover.chosen,
        vec![true, false],
        "configured models start selected"
    );
    // Toggle: drop ns/a, add ns/new, adopt.
    editor.key(key(KeyCode::Enter));
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Enter));
    editor.key(ctrl('s'));
    let ids: Vec<_> = editor.models.iter().map(|m| m.model.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["ns/b", "ns/new"],
        "unlisted ns/b kept, ns/a dropped"
    );
    assert_eq!(editor.models[1].model.context_window, Some(64_000));

    // An empty listing is not an error, and adopting nothing persists nothing.
    focus(&mut editor, Row::Fetch);
    let Step::Send(calls) = editor.key(key(KeyCode::Enter)) else {
        panic!("fetch")
    };
    let (id, CustomCall::Discover(request)) = &calls[0] else {
        panic!("discover")
    };
    editor.apply(*id, found(request.generation, &[]));
    assert!(
        editor
            .status
            .as_ref()
            .unwrap()
            .0
            .contains("listed no models")
    );
    // Closing retires a running discovery.
    focus(&mut editor, Row::Fetch);
    let Step::Send(calls) = editor.key(key(KeyCode::Enter)) else {
        panic!()
    };
    let (_, CustomCall::Discover(request)) = &calls[0] else {
        panic!()
    };
    let generation = request.generation;
    editor.ask = None;
    let closing = editor.close();
    assert_eq!(
        closing,
        Step::CloseAfter(vec![(
            closing_id(&closing),
            CustomCall::Cancel { generation }
        )])
    );
}

#[test]
fn discovery_marks_each_choice_once_and_updates_its_selection_count() {
    let mut editor = loaded(Some(route()));
    discovery(&mut editor, &["ns/a", "ns/new", "ns/other"], false, 3);
    let discover = editor.discover.as_ref().expect("discovery");
    assert_eq!(discover.chosen, vec![true, false, false]);
    assert_eq!(discover.selected, 1);
    assert!(discover.picker.title.contains("1/3 selected"));
    let shown = screen(&mut editor, 80, 30);
    assert_eq!(shown.matches('✓').count(), 1, "{shown}");
    assert!(!shown.contains("✓✓") && !shown.contains("✓ ✓"), "{shown}");
    assert!(shown.contains("▌ ns/a"), "focus and selection are distinct");
    for hint in ["enter toggle", "ctrl+d all", "ctrl+s confirm", "esc cancel"] {
        assert!(shown.contains(hint), "missing {hint:?}:\n{shown}");
    }

    // Navigation alone never toggles.
    editor.key(key(KeyCode::Down));
    assert_eq!(
        editor.discover.as_ref().unwrap().chosen,
        vec![true, false, false]
    );
    let shown = screen(&mut editor, 80, 30);
    assert_eq!(shown.matches('✓').count(), 1, "{shown}");
    assert!(shown.contains("▌ ns/new"), "{shown}");

    editor.key(key(KeyCode::Enter));
    assert_eq!(
        editor.discover.as_ref().unwrap().chosen,
        vec![true, true, false]
    );
    assert_eq!(editor.discover.as_ref().unwrap().selected, 2);
    let shown = screen(&mut editor, 80, 30);
    assert_eq!(shown.matches('✓').count(), 2, "{shown}");

    // Ctrl+D is select-all when anything matches is unselected, then
    // clear-all, without typing into the filter.
    editor.key(ctrl('d'));
    assert_eq!(
        editor.discover.as_ref().unwrap().chosen,
        vec![true, true, true]
    );
    assert_eq!(editor.discover.as_ref().unwrap().selected, 3);
    assert!(
        editor
            .discover
            .as_ref()
            .unwrap()
            .picker
            .title
            .contains("3/3 selected")
    );
    editor.key(ctrl('d'));
    assert_eq!(
        editor.discover.as_ref().unwrap().chosen,
        vec![false, false, false]
    );
    assert_eq!(editor.discover.as_ref().unwrap().selected, 0);
    assert!(
        editor
            .discover
            .as_ref()
            .unwrap()
            .picker
            .query
            .text()
            .is_empty()
    );

    // A plain "d" filters and never toggles.
    editor.key(key(KeyCode::Char('d')));
    assert_eq!(
        editor.discover.as_ref().unwrap().chosen,
        vec![false, false, false]
    );
    assert_eq!(editor.discover.as_ref().unwrap().picker.query.text(), "d");
    editor.key(ctrl('d'));
    assert_eq!(
        editor.discover.as_ref().unwrap().chosen,
        vec![false, false, false],
        "zero matches are a no-op"
    );
}

#[test]
fn discovery_bulk_selection_covers_offscreen_matches_only() {
    let mut editor = loaded(Some(route()));
    let ids: Vec<String> = (0..20)
        .map(|index| format!("ns/model-{index:02}"))
        .collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut all = ids.clone();
    all.push("ns/kept-outside-filter");
    discovery(&mut editor, &all, false, all.len() as u64);
    assert_eq!(editor.discover.as_ref().unwrap().selected, 0);

    // Select everything first, so clearing a filtered subset shows that
    // hidden nonmatches keep their choice.
    editor.key(ctrl('d'));
    assert_eq!(editor.discover.as_ref().unwrap().selected, all.len());
    editor.paste("model");
    assert_eq!(
        editor.discover.as_ref().unwrap().picker.query.text(),
        "model"
    );
    assert!(
        editor
            .discover
            .as_ref()
            .unwrap()
            .picker
            .title
            .contains("21/21")
    );
    assert!(
        editor
            .discover
            .as_ref()
            .unwrap()
            .picker
            .hint
            .contains("matches")
    );

    editor.key(ctrl('d'));
    let discover = editor.discover.as_ref().unwrap();
    assert_eq!(discover.selected, 1, "only the 20 matches were cleared");
    assert!(discover.chosen[20], "the hidden nonmatch stays selected");
    assert!(discover.chosen[..20].iter().all(|chosen| !chosen));
    assert!(discover.picker.title.contains("1/21 selected"));
    assert!(discover.picker.title.contains("+1 pending"));

    editor.key(ctrl('d'));
    let discover = editor.discover.as_ref().unwrap();
    assert_eq!(discover.selected, 21);
    assert!(discover.chosen.iter().all(|chosen| *chosen));

    // A filter with no matches cannot change anything.
    for _ in 0.."model".len() {
        editor.key(key(KeyCode::Backspace));
    }
    editor.paste("zzz");
    editor.key(ctrl('d'));
    let discover = editor.discover.as_ref().unwrap();
    assert_eq!(discover.selected, 21);
    assert!(discover.chosen.iter().all(|chosen| *chosen));
    assert!(discover.picker.title.contains("21/21 selected"));

    // Clearing the filter restores visibility without changing choices.
    for _ in 0..3 {
        editor.key(key(KeyCode::Backspace));
    }
    assert_eq!(editor.discover.as_ref().unwrap().selected, 21);
    assert_eq!(editor.discover.as_ref().unwrap().chosen.len(), 21);
}

#[test]
fn discovery_filtered_bulk_completes_a_mixed_selection() {
    let mut editor = loaded(Some(route_with(&[])));
    discovery(&mut editor, &["ns/alpha", "ns/beta"], false, 2);
    editor.key(ctrl('d')); // every candidate
    editor.key(ctrl('d')); // clear again
    editor.key(key(KeyCode::Enter)); // alpha only
    editor.paste("beta");
    editor.key(ctrl('d'));
    let discover = editor.discover.as_ref().unwrap();
    assert_eq!(discover.chosen, vec![true, true]);
    assert!(discover.picker.title.contains("2/2 selected"));
    assert_eq!(editor.key(ctrl('s')), Step::Stay);
    assert_eq!(editor.models.len(), 2);
}

#[test]
fn discovery_confirm_only_changes_the_transient_draft() {
    let mut editor = loaded(Some(route()));
    discovery(&mut editor, &["ns/a", "ns/new"], false, 2);
    editor.key(ctrl('d'));
    assert_eq!(editor.key(ctrl('s')), Step::Stay);
    assert!(editor.discover.is_none());
    assert!(editor.pending.is_none(), "no Harness write from confirm");
    assert!(
        editor
            .status
            .as_ref()
            .unwrap()
            .0
            .contains("1 added · 0 removed · save to keep")
    );
    let ids: Vec<_> = editor.models.iter().map(|m| m.model.id.as_str()).collect();
    assert_eq!(ids, ["ns/a", "ns/b", "ns/new"], "unlisted ns/b kept");
    assert!(editor.dirty(), "provider Save is still required");

    // Deselecting a returned existing model is a pending removal.
    let mut editor = loaded(Some(route()));
    discovery(&mut editor, &["ns/a", "ns/new"], false, 2);
    editor.key(key(KeyCode::Enter));
    assert_eq!(editor.key(ctrl('s')), Step::Stay);
    assert!(
        editor
            .status
            .as_ref()
            .unwrap()
            .0
            .contains("0 added · 1 removed · save to keep")
    );
    let ids: Vec<_> = editor.models.iter().map(|m| m.model.id.as_str()).collect();
    assert_eq!(ids, ["ns/b"], "only the deselected returned model left");
    assert!(editor.pending.is_none());
}

#[test]
fn discovery_reports_pending_changes_and_escape_discards_them() {
    let mut editor = loaded(Some(route()));
    discovery(&mut editor, &["ns/a", "ns/new"], true, 5000);
    let discover = editor.discover.as_ref().unwrap();
    assert!(
        discover
            .picker
            .title
            .contains("Models · 1/2 selected · 2/5000 shown"),
        "{}",
        discover.picker.title
    );
    let narrow = screen(&mut editor, 44, 10);
    assert!(
        narrow.contains("2/5000 shown"),
        "truncation stays visible at 44 columns:\n{narrow}"
    );

    // Deselecting the returned model is a pending removal; selecting the
    // new candidate is a pending addition.
    editor.key(key(KeyCode::Enter));
    assert!(
        editor
            .discover
            .as_ref()
            .unwrap()
            .picker
            .title
            .contains("-1 pending")
    );
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Enter));
    let discover = editor.discover.as_ref().unwrap();
    assert!(discover.picker.title.contains("+1/-1 pending"));
    assert_eq!(discover.selected, 1);

    assert_eq!(editor.key(key(KeyCode::Esc)), Step::Stay);
    assert!(editor.discover.is_none());
    let ids: Vec<_> = editor.models.iter().map(|m| m.model.id.as_str()).collect();
    assert_eq!(ids, ["ns/a", "ns/b"], "Esc restored the draft");
    assert!(!editor.models_touched);
}

#[test]
fn discovery_selection_stays_visible_and_compact_in_small_terminals() {
    let mut editor = loaded(Some(route()));
    discovery(
        &mut editor,
        &[
            "ns/a",
            "ns/very-long-model-name-that-needs-truncation",
            "ns/other",
        ],
        false,
        3,
    );
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Enter));
    for (width, height) in [(44, 10), (20, 6)] {
        let shown = screen(&mut editor, width, height);
        assert_eq!(shown.matches('✓').count(), 2, "{width}x{height}:\n{shown}");
        assert!(!shown.contains("✓✓") && !shown.contains("✓ ✓"), "{shown}");
        assert!(
            shown
                .lines()
                .all(|line| line.chars().count() <= usize::from(width)),
            "{width}x{height}:\n{shown}"
        );
        if width >= 44 {
            assert!(shown.contains("ctrl+s confirm"), "{shown}");
        }
        assert!(shown.contains("esc cancel"), "{shown}");
    }
}

fn closing_id(step: &Step) -> u64 {
    match step {
        Step::CloseAfter(calls) => calls[0].0,
        _ => 0,
    }
}

fn edit_model(editor: &mut ProviderEditor, index: usize) {
    focus(editor, Row::Model(index));
    editor.key(key(KeyCode::Enter));
    assert_eq!(editor.form.as_ref().unwrap().index, Some(index));
}

fn focus_form(editor: &mut ProviderEditor, row: ModelRow) {
    let form = editor.form.as_mut().expect("form is open");
    form.focus = model_rows(form.index)
        .iter()
        .position(|known| *known == row)
        .expect("model row");
}

fn open_reasoning(editor: &mut ProviderEditor) {
    focus_form(editor, ModelRow::Reasoning);
    editor.key(key(KeyCode::Enter));
    assert!(
        editor
            .form
            .as_ref()
            .is_some_and(|form| form.reasoning.is_some()),
        "reasoning selector opened"
    );
}

#[test]
fn model_form_placeholders_are_short_and_hints_follow_focus() {
    let mut editor = loaded(Some(route()));
    edit_model(&mut editor, 1);
    let shown = screen(&mut editor, 100, 30);
    assert!(shown.contains("Edit model · ns/b"), "{shown}");
    assert!(shown.contains("Inherit"), "{shown}");
    assert!(!shown.contains("level[=wire],"), "{shown}");
    assert!(shown.contains("exact endpoint ID"), "{shown}");

    // Empty fields keep short placeholders, not always-visible syntax.
    let mut add = loaded(Some(route()));
    focus(&mut add, Row::AddModel);
    add.key(key(KeyCode::Enter));
    let shown = screen(&mut add, 100, 30);
    assert!(shown.contains("Add model"), "{shown}");
    for placeholder in ["Required", "Optional", "Inherit"] {
        assert!(shown.contains(placeholder), "{shown}");
    }
    assert!(!shown.contains("level[=wire],"), "{shown}");

    for (row, hint) in [
        (ModelRow::Name, "optional display name"),
        (ModelRow::Context, "tokens · empty inherits"),
        (ModelRow::MaxTokens, "tokens · empty inherits"),
        (ModelRow::Input, "text,image · empty inherits"),
        (ModelRow::Reasoning, "enter choose · map level[=wire]"),
        (ModelRow::Done, "enter save model"),
    ] {
        focus_form(&mut editor, row);
        let shown = screen(&mut editor, 100, 30);
        assert!(shown.contains(hint), "{row:?} hint {hint:?}\n{shown}");
    }

    // An error stays visible below the form and clears on the next edit.
    focus_form(&mut editor, ModelRow::Input);
    editor.form.as_mut().unwrap().fields[4].set("video");
    focus_form(&mut editor, ModelRow::Done);
    editor.key(key(KeyCode::Enter));
    assert!(screen(&mut editor, 100, 30).contains("Unknown input type video"));
    assert!(
        screen(&mut editor, 44, 10).contains("Unknown input type video"),
        "narrow layouts keep the validation message visible"
    );
    focus_form(&mut editor, ModelRow::Input);
    editor.key(key(KeyCode::Char('x')));
    assert!(editor.form.as_ref().unwrap().error.is_none());

    // Essential navigation survives even when field detail is dropped.
    focus_form(&mut add, ModelRow::Id);
    let narrow = screen(&mut add, 44, 10);
    assert!(
        narrow.contains("tab next") && narrow.contains("esc cancel"),
        "narrow form keeps navigation:\n{narrow}"
    );

    // The sub-view names itself instead of keeping the provider title.
    for (width, height) in [(44, 10), (20, 6)] {
        let shown = screen(&mut add, width, height);
        assert!(
            shown
                .lines()
                .all(|line| line.chars().count() <= usize::from(width)),
            "{width}x{height}:\n{shown}"
        );
    }
}

#[test]
fn reasoning_selector_preserves_mappings_and_distinguishes_states() {
    let levels = caps(None).levels;
    let mut editor = loaded(Some(route()));
    edit_model(&mut editor, 1);
    editor.form.as_mut().unwrap().fields[5].set("low=lo,high=,off");
    open_reasoning(&mut editor);
    {
        let chooser = editor.form.as_ref().unwrap().reasoning.as_ref().unwrap();
        assert_eq!(
            chooser.state,
            Reasoning::Levels(vec![
                ("low".into(), Some("lo".into())),
                ("high".into(), None),
                ("off".into(), Some("off".into())),
            ])
        );
        let items = chooser.items();
        assert_eq!(
            items.iter().filter(|item| item.badge.is_some()).count(),
            3,
            "Inherit and Disabled are not selected"
        );
        assert!(
            items
                .iter()
                .any(|item| item.label == "high" && item.detail == "wire: none")
        );
        assert!(
            items
                .iter()
                .any(|item| item.label == "low" && item.detail == "wire: lo")
        );
        let shown = screen(&mut editor, 100, 30);
        assert_eq!(shown.matches('✓').count(), 3, "{shown}");
        assert!(!shown.contains("✓✓") && !shown.contains("✓ ✓"), "{shown}");
    }

    // Cancel leaves the working copy and the field untouched.
    editor.key(key(KeyCode::Esc));
    assert!(editor.form.as_ref().unwrap().reasoning.is_none());
    assert_eq!(
        editor.form.as_ref().unwrap().fields[5].text(),
        "low=lo,high=,off"
    );

    // Deselect one mapped level; the other custom mapping survives.
    open_reasoning(&mut editor);
    for _ in 0..4 {
        editor.key(key(KeyCode::Down));
    }
    editor.key(key(KeyCode::Enter));
    assert_eq!(editor.key(ctrl('s')), Step::Stay);
    let form = editor.form.as_ref().unwrap();
    assert!(form.reasoning.is_none());
    assert_eq!(form.fields[5].text(), "low=lo,off");
    assert_eq!(form.notice.as_deref(), Some("Reasoning: low=lo,off"));
    assert!(editor.pending.is_none(), "no provider write from the form");
    let model = form
        .model(Some(&route().models[1]), &levels, &caps(None).modalities)
        .unwrap();
    assert_eq!(
        model.reasoning,
        Reasoning::Levels(vec![
            ("low".into(), Some("lo".into())),
            ("off".into(), Some("off".into())),
        ])
    );

    // An advertised "off" level is a mapping, not the disabled state.
    editor.form.as_mut().unwrap().fields[5].set("");
    open_reasoning(&mut editor);
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Enter));
    editor.key(ctrl('s'));
    let form = editor.form.as_ref().unwrap();
    assert_eq!(form.fields[5].text(), "off");
    assert_eq!(form.notice.as_deref(), Some("Reasoning: off"));
    assert_eq!(
        form.model(Some(&route().models[1]), &levels, &caps(None).modalities)
            .unwrap()
            .reasoning,
        Reasoning::Levels(vec![("off".into(), Some("off".into()))])
    );

    // Disabled is explicit and distinct from the level.
    open_reasoning(&mut editor);
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Enter));
    editor.key(ctrl('s'));
    let form = editor.form.as_ref().unwrap();
    assert_eq!(form.fields[5].text(), "-");
    assert_eq!(form.notice.as_deref(), Some("Reasoning disabled"));

    // Inherit clears the mapping.
    open_reasoning(&mut editor);
    editor.key(key(KeyCode::Enter));
    editor.key(ctrl('s'));
    let form = editor.form.as_ref().unwrap();
    assert!(form.fields[5].is_empty());
    assert_eq!(form.notice.as_deref(), Some("Reasoning inherited"));

    // Clearing the final selected level returns to Inherit rather than
    // leaving an empty explicit selection.
    let mut editor = loaded(Some(route()));
    edit_model(&mut editor, 1);
    editor.form.as_mut().unwrap().fields[5].set("low");
    open_reasoning(&mut editor);
    for _ in 0..3 {
        editor.key(key(KeyCode::Down));
    }
    editor.key(key(KeyCode::Enter));
    assert_eq!(
        editor
            .form
            .as_ref()
            .unwrap()
            .reasoning
            .as_ref()
            .unwrap()
            .state,
        Reasoning::Inherit
    );
    editor.key(ctrl('s'));
    assert!(editor.form.as_ref().unwrap().fields[5].is_empty());
}

#[test]
fn reasoning_toggles_restore_custom_and_null_mappings() {
    // Custom and explicit-null wire meanings survive a transient
    // deselect/reselect within one picker session.
    let mut chooser = ReasoningPicker::open("low=lo,high=", &caps(None).levels).unwrap();
    chooser.choose("level:low");
    assert!(
        !chooser
            .items()
            .iter()
            .any(|item| item.label == "low" && item.badge.is_some())
    );
    chooser.choose("level:low");
    let state = match &chooser.state {
        Reasoning::Levels(entries) => entries.clone(),
        other => panic!("expected levels, got {other:?}"),
    };
    assert!(
        state.contains(&("low".into(), Some("lo".into()))),
        "{state:?}"
    );
    assert!(state.contains(&("high".into(), None)), "{state:?}");
    assert!(reasoning_text(&chooser.state).contains("low=lo"));

    chooser.choose("level:high");
    chooser.choose("level:high");
    let state = match &chooser.state {
        Reasoning::Levels(entries) => entries.clone(),
        other => panic!("expected levels, got {other:?}"),
    };
    assert!(
        state.contains(&("high".into(), None)),
        "null mapping restored: {state:?}"
    );

    // Inherit/Disabled do not erase remembered mappings.
    chooser.choose("inherit");
    chooser.choose("level:low");
    let state = match &chooser.state {
        Reasoning::Levels(entries) => entries.clone(),
        other => panic!("expected levels, got {other:?}"),
    };
    assert!(
        state.contains(&("low".into(), Some("lo".into()))),
        "{state:?}"
    );

    // An unlisted existing mapping is remembered too.
    let mut unlisted = ReasoningPicker::open("ultra=u", &[]).unwrap();
    unlisted.choose("level:ultra");
    unlisted.choose("level:ultra");
    let state = match &unlisted.state {
        Reasoning::Levels(entries) => entries.clone(),
        other => panic!("expected levels, got {other:?}"),
    };
    assert!(
        state.contains(&("ultra".into(), Some("u".into()))),
        "{state:?}"
    );

    // A level that was never selected still gets its ordinary identity
    // mapping.
    let mut fresh = ReasoningPicker::open("", &caps(None).levels).unwrap();
    fresh.choose("level:low");
    let state = match &fresh.state {
        Reasoning::Levels(entries) => entries.clone(),
        other => panic!("expected levels, got {other:?}"),
    };
    assert_eq!(state, vec![("low".into(), Some("low".into()))]);
}

#[test]
fn loaded_unlisted_reasoning_survives_edits_and_provider_save() {
    let mut model = route().models[1].clone();
    model.reasoning = Reasoning::Levels(vec![("ultra".into(), Some("u".into()))]);
    let mut route = route();
    route.models[1] = model.clone();

    // An unrelated field edit reaches Save with no reasoning patch.
    let mut editor = loaded(Some(route.clone()));
    edit_model(&mut editor, 1);
    focus_form(&mut editor, ModelRow::Name);
    type_text(&mut editor, "!");
    focus_form(&mut editor, ModelRow::Done);
    editor.key(key(KeyCode::Enter));
    assert_eq!(editor.models[1].model.reasoning, model.reasoning);
    let (_, save) = sent_save(editor.key(ctrl('s')));
    let edits = save.models.expect("changed model");
    assert_eq!(edits[1].patch.name, Some(Some("B!".into())));
    assert_eq!(edits[1].patch.reasoning, None);

    // Confirming the picker without changes also sends no reasoning
    // patch, so Harness never sees a re-serialized unlisted level.
    let mut editor = loaded(Some(route.clone()));
    edit_model(&mut editor, 1);
    open_reasoning(&mut editor);
    editor.key(ctrl('s'));
    focus_form(&mut editor, ModelRow::Done);
    editor.key(key(KeyCode::Enter));
    let (_, save) = sent_save(editor.key(ctrl('s')));
    assert_eq!(save.models.expect("changed model")[1].patch.reasoning, None);

    // Changing an advertised level keeps the unlisted level in the map;
    // the changed map is sent to Harness for authoritative validation.
    let mut editor = loaded(Some(route));
    edit_model(&mut editor, 1);
    open_reasoning(&mut editor);
    for _ in 0..3 {
        editor.key(key(KeyCode::Down));
    }
    editor.key(key(KeyCode::Enter));
    editor.key(ctrl('s'));
    focus_form(&mut editor, ModelRow::Done);
    editor.key(key(KeyCode::Enter));
    let (_, save) = sent_save(editor.key(ctrl('s')));
    let patch = save.models.expect("changed model")[1]
        .patch
        .reasoning
        .clone()
        .expect("reasoning changed");
    assert_eq!(
        patch,
        Reasoning::Levels(vec![
            ("ultra".into(), Some("u".into())),
            ("low".into(), Some("low".into())),
        ])
    );
}

#[test]
fn reasoning_selector_keeps_unlisted_levels_and_empty_schemas() {
    let levels = caps(None).levels;
    let mut editor = loaded(Some(route()));
    edit_model(&mut editor, 1);
    editor.form.as_mut().unwrap().fields[5].set("ultra=u");
    open_reasoning(&mut editor);
    {
        let chooser = editor.form.as_ref().unwrap().reasoning.as_ref().unwrap();
        assert!(
            chooser
                .levels
                .iter()
                .any(|(level, advertised)| level == "ultra" && !advertised)
        );
        assert!(
            chooser
                .items()
                .iter()
                .any(|item| item.label == "ultra" && item.detail == "not advertised · wire: u")
        );
    }
    editor.key(ctrl('s'));
    assert_eq!(editor.form.as_ref().unwrap().fields[5].text(), "ultra=u");
    assert!(
        editor
            .form
            .as_ref()
            .unwrap()
            .model(Some(&route().models[1]), &levels, &caps(None).modalities)
            .unwrap_err()
            .contains("ultra")
    );

    // Without advertised levels, existing state still has a selector and
    // inheriting/disabling remain available.
    let mut chooser = ReasoningPicker::open("custom=c", &[]).unwrap();
    assert_eq!(chooser.levels.len(), 1);
    assert!(!chooser.levels[0].1);
    assert!(
        chooser
            .picker
            .items
            .iter()
            .any(|item| item.label == "custom")
    );
    chooser.choose("inherit");
    assert_eq!(chooser.state, Reasoning::Inherit);
    chooser.choose("disabled");
    assert_eq!(chooser.state, Reasoning::Off);
}

#[test]
fn reasoning_selector_cancels_bulk_toggles_and_stays_compact() {
    let mut editor = loaded(Some(route()));
    edit_model(&mut editor, 1);
    open_reasoning(&mut editor);
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Enter));
    assert!(matches!(
        editor
            .form
            .as_ref()
            .unwrap()
            .reasoning
            .as_ref()
            .unwrap()
            .state,
        Reasoning::Levels(_)
    ));
    editor.key(key(KeyCode::Esc));
    assert!(editor.form.as_ref().unwrap().fields[5].is_empty());

    // Render normal and small layouts; a tick never duplicates.
    open_reasoning(&mut editor);
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Down));
    editor.key(key(KeyCode::Enter));
    for (width, height) in [(100, 30), (44, 10), (20, 6)] {
        let shown = screen(&mut editor, width, height);
        assert_eq!(shown.matches('✓').count(), 1, "{width}x{height}:\n{shown}");
        assert!(!shown.contains("✓✓") && !shown.contains("✓ ✓"), "{shown}");
        assert!(
            shown
                .lines()
                .all(|line| line.chars().count() <= usize::from(width)),
            "{width}x{height}:\n{shown}"
        );
        if width >= 44 {
            assert!(shown.contains("ctrl+s done"), "{shown}");
        }
        assert!(shown.contains("esc cancel"), "{shown}");
    }
}

#[test]
fn model_removal_is_visible_navigable_and_never_a_side_effect() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let mut editor = loaded(Some(route()));
        focus(&mut editor, Row::Model(0));
        let shown = screen(&mut editor, 100, 30);
        assert!(
            shown.contains("enter edit · backspace remove"),
            "model rows explain removal:\n{shown}"
        );
        focus(&mut editor, Row::AddModel);
        assert!(
            !screen(&mut editor, 100, 30).contains("enter edit · backspace remove"),
            "the hint belongs to configured model rows"
        );

        edit_model(&mut editor, 0);
        assert!(screen(&mut editor, 100, 30).contains("Remove model"));
        focus_form(&mut editor, ModelRow::Done);
        let buffer = rendered(&mut editor, 100, 30);
        let (done_y, done_x) = at(&buffer, 100, 30, " Done ");
        assert_eq!(buffer[(done_x, done_y)].fg, t.accent);
        focus_form(&mut editor, ModelRow::Remove);
        let buffer = rendered(&mut editor, 100, 30);
        let (remove_y, remove_x) = at(&buffer, 100, 30, " Remove model ");
        let (done_y, done_x) = at(&buffer, 100, 30, " Done ");
        assert_eq!(buffer[(remove_x, remove_y)].fg, t.accent, "selected remove");
        assert_eq!(buffer[(done_x, done_y)].fg, t.text, "released done");

        // Left/right follows the visible pair and outward arrows are no-ops.
        editor.key(key(KeyCode::Left));
        assert_eq!(
            model_rows(editor.form.as_ref().unwrap().index)[editor.form.as_ref().unwrap().focus],
            ModelRow::Remove
        );
        editor.key(key(KeyCode::Left));
        assert_eq!(editor.form.as_ref().unwrap().focus, 6);
        editor.key(key(KeyCode::Right));
        assert_eq!(editor.form.as_ref().unwrap().focus, 7);
        editor.key(key(KeyCode::Right));
        assert_eq!(editor.form.as_ref().unwrap().focus, 7);
        assert_eq!(editor.models.len(), 2, "navigation removed nothing");
        assert!(editor.form.is_some());

        // Add model has only Done, and no horizontal partner to reach.
        let mut add = loaded(Some(route()));
        focus(&mut add, Row::AddModel);
        add.key(key(KeyCode::Enter));
        assert!(!screen(&mut add, 100, 30).contains("Remove model"));
        focus_form(&mut add, ModelRow::Done);
        add.key(key(KeyCode::Left));
        assert_eq!(
            model_rows(add.form.as_ref().unwrap().index)[add.form.as_ref().unwrap().focus],
            ModelRow::Done
        );
    });
}

#[test]
fn removing_models_from_rows_and_the_form_is_equivalent() {
    // First, middle and last row removal keeps the remaining order and a
    // usable focus.
    for (ids, index, remaining) in [
        (&["ns/a", "ns/b"][..], 0, &["ns/b"][..]),
        (&["ns/a", "ns/b"][..], 1, &["ns/a"][..]),
        (&["ns/a", "ns/mid", "ns/z"][..], 1, &["ns/a", "ns/z"][..]),
        (&["ns/a", "ns/b", "ns/z"][..], 2, &["ns/a", "ns/b"][..]),
    ] {
        let mut editor = loaded(Some(route_with(ids)));
        focus(&mut editor, Row::Model(index));
        assert_eq!(editor.key(key(KeyCode::Backspace)), Step::Stay);
        let now: Vec<_> = editor.models.iter().map(|m| m.model.id.as_str()).collect();
        assert_eq!(now, remaining, "{ids:?} without {index}");
        assert!(editor.models_touched);
        assert!(
            editor
                .status
                .as_ref()
                .is_some_and(|(text, _)| text == "Model removed · save to keep")
        );
        let focused = editor.focused();
        assert!(
            editor.rows().contains(&focused),
            "focus stayed inside the editor"
        );
        if index + 1 == ids.len() {
            assert_eq!(focused, Row::AddModel, "last removal lands on Add model");
        } else {
            assert_eq!(focused, Row::Model(index), "focus follows the next model");
        }
    }

    // The shortcut and the explicit action send the same revision-checked
    // draft to Harness.
    let mut shortcut = loaded(Some(route_with(&["ns/a", "ns/b", "ns/z"])));
    focus(&mut shortcut, Row::Model(1));
    shortcut.key(key(KeyCode::Backspace));
    let (_, from_row) = sent_save(shortcut.key(ctrl('s')));
    let mut form = loaded(Some(route_with(&["ns/a", "ns/b", "ns/z"])));
    edit_model(&mut form, 1);
    focus_form(&mut form, ModelRow::Remove);
    assert_eq!(form.key(key(KeyCode::Enter)), Step::Stay);
    assert!(form.form.is_none());
    assert_eq!(form.models.len(), 2);
    let (_, from_form) = sent_save(form.key(ctrl('s')));
    assert_eq!(from_row, from_form);
    assert_eq!(from_row.models.unwrap().len(), 2);
    assert_eq!(
        form.base.as_ref().unwrap().models.len(),
        3,
        "base untouched"
    );
}

#[test]
fn removing_a_new_draft_model_and_the_last_model_uses_the_draft_flow() {
    let mut editor = loaded(None);
    focus(&mut editor, Row::AddModel);
    editor.key(key(KeyCode::Enter));
    focus_form(&mut editor, ModelRow::Id);
    type_text(&mut editor, "ns/new");
    focus_form(&mut editor, ModelRow::Done);
    editor.key(key(KeyCode::Enter));
    assert_eq!(editor.models.len(), 1);
    focus(&mut editor, Row::Model(0));
    editor.key(key(KeyCode::Backspace));
    assert!(editor.models.is_empty());
    assert!(editor.models_touched);

    let mut editor = loaded(Some(route_with(&["only"])));
    focus(&mut editor, Row::Model(0));
    editor.key(key(KeyCode::Delete));
    assert!(editor.models.is_empty());
    let (_, save) = sent_save(editor.key(ctrl('s')));
    assert_eq!(save.models, Some(Vec::new()));
    assert_eq!(save.revision, 5);
    assert_eq!(save.expect_ref, Some(Some("GW_API_KEY".into())));

    // Text editing inside the form only deletes characters, never models.
    let mut editor = loaded(Some(route()));
    edit_model(&mut editor, 1);
    focus_form(&mut editor, ModelRow::Name);
    editor.key(key(KeyCode::Backspace));
    assert_eq!(editor.models.len(), 2);
    assert!(editor.form.is_some());
    assert!(editor.form.as_ref().unwrap().fields[1].is_empty());

    // Cancelling the provider draft leaves the loaded route as it was.
    editor.key(key(KeyCode::Esc));
    assert!(editor.form.is_none());
    focus(&mut editor, Row::Model(0));
    editor.key(key(KeyCode::Backspace));
    assert_eq!(editor.models.len(), 1);
    editor.key(key(KeyCode::Esc));
    assert!(matches!(editor.ask, Some((Ask::Discard, false))));
    editor.key(key(KeyCode::Right));
    assert_eq!(editor.key(key(KeyCode::Enter)), Step::Close);
    assert_eq!(editor.base.as_ref().unwrap().models.len(), 2);
}

#[test]
fn model_form_removal_stays_compact_in_small_terminals() {
    let mut editor = loaded(Some(route()));
    edit_model(&mut editor, 1);
    for (width, height) in [(44, 10), (20, 6)] {
        let shown = screen(&mut editor, width, height);
        assert!(
            shown
                .lines()
                .all(|line| line.chars().count() <= usize::from(width)),
            "{width}x{height}:\n{shown}"
        );
        if width >= 44 {
            assert!(shown.contains("Remove model"), "{shown}");
            assert!(shown.contains("Done"), "{shown}");
        }
    }
    focus_form(&mut editor, ModelRow::Remove);
    assert_eq!(editor.key(key(KeyCode::Enter)), Step::Stay);
    assert!(editor.form.is_none());
    assert_eq!(editor.models.len(), 1);
}

#[test]
fn reasoning_selector_filtering_accepts_paste() {
    let mut editor = loaded(Some(route()));
    edit_model(&mut editor, 1);
    open_reasoning(&mut editor);
    editor.paste("lo");
    let chooser = editor.form.as_ref().unwrap().reasoning.as_ref().unwrap();
    assert_eq!(chooser.picker.query.text(), "lo");
    assert!(chooser.picker.current().is_some());
    editor.key(key(KeyCode::Esc));
    assert!(editor.form.as_ref().unwrap().fields[5].is_empty());
}

#[test]
fn all_six_provider_polish_changes_compose_in_one_session() {
    let mut editor = loaded(Some(route()));

    // The typed-key hint is plain and Backspace leaves only when
    // the field is empty.
    focus(&mut editor, Row::Key);
    editor.key(key(KeyCode::Right));
    assert!(screen(&mut editor, 44, 10).contains("Backspace to cancel"));
    editor.key(key(KeyCode::Backspace));
    assert_eq!(editor.key_choice, KeyChoice::Keep);

    // Action focus and the footer pair are keyboard reachable.
    focus(&mut editor, Row::AddModel);
    assert!(screen(&mut editor, 44, 10).contains("▌ + Add model"));
    focus(&mut editor, Row::Cancel);
    editor.key(key(KeyCode::Right));
    assert_eq!(editor.focused(), Row::Save);
    editor.key(key(KeyCode::Left));
    assert_eq!(editor.focused(), Row::Cancel);

    // Select a schema level without memorizing the syntax.
    edit_model(&mut editor, 1);
    for (width, height) in [(44, 10), (20, 6)] {
        let shown = screen(&mut editor, width, height);
        assert!(
            shown
                .lines()
                .all(|line| line.chars().count() <= usize::from(width)),
            "{width}x{height}:\n{shown}"
        );
    }
    open_reasoning(&mut editor);
    for (width, height) in [(44, 10), (20, 6)] {
        let shown = screen(&mut editor, width, height);
        assert!(
            shown
                .lines()
                .all(|line| line.chars().count() <= usize::from(width)),
            "{width}x{height}:\n{shown}"
        );
    }
    for _ in 0..3 {
        editor.key(key(KeyCode::Down));
    }
    editor.key(key(KeyCode::Enter));
    editor.key(ctrl('s'));
    assert_eq!(editor.form.as_ref().unwrap().fields[5].text(), "low");
    focus_form(&mut editor, ModelRow::Done);
    editor.key(key(KeyCode::Enter));

    // Remove the first configured model from Edit model.
    edit_model(&mut editor, 0);
    focus_form(&mut editor, ModelRow::Remove);
    editor.key(key(KeyCode::Enter));
    assert_eq!(editor.models.len(), 1);
    assert_eq!(editor.models[0].model.id, "ns/b");
    assert!(
        editor
            .status
            .as_ref()
            .is_some_and(|(text, _)| text == "Model removed · save to keep")
    );

    // Bulk-select all fetched candidates and confirm the draft.
    discovery(&mut editor, &["ns/a", "ns/new"], false, 2);
    for (width, height) in [(44, 10), (20, 6)] {
        let shown = screen(&mut editor, width, height);
        assert!(
            shown
                .lines()
                .all(|line| line.chars().count() <= usize::from(width)),
            "{width}x{height}:\n{shown}"
        );
    }
    editor.key(ctrl('d'));
    editor.key(ctrl('s'));
    let ids: Vec<_> = editor.models.iter().map(|m| m.model.id.as_str()).collect();
    assert_eq!(ids, ["ns/b", "ns/a", "ns/new"]);

    // Finish through the footer save, with the edit still attached to
    // the model Harness already knew.
    focus(&mut editor, Row::Cancel);
    editor.key(key(KeyCode::Right));
    let (_, save) = sent_save(editor.key(key(KeyCode::Enter)));
    let models = save.models.expect("model changes sent");
    assert_eq!(models.len(), 3);
    assert_eq!(models[0].from.as_deref(), Some("ns/b"));
    assert_eq!(
        models[0].patch.reasoning,
        Some(Reasoning::Levels(vec![("low".into(), Some("low".into()))]))
    );
    assert!(models[1].from.is_none() && models[2].from.is_none());
}

#[test]
fn model_form_validates_against_schema_choices() {
    let caps = caps(None);
    let mut form = ModelForm::edit(None, &CustomModel::default());
    assert!(form.model(None, &caps.levels, &caps.modalities).is_err());
    form.fields[0].set("m");
    form.fields[4].set("text,video");
    assert!(
        form.model(None, &caps.levels, &caps.modalities)
            .unwrap_err()
            .contains("video")
    );
    form.fields[4].set("text,image");
    form.fields[5].set("ultra");
    assert!(
        form.model(None, &caps.levels, &caps.modalities)
            .unwrap_err()
            .contains("ultra")
    );
    form.fields[5].set("off=,high");
    let model = form.model(None, &caps.levels, &caps.modalities).unwrap();
    assert_eq!(
        model.reasoning,
        Reasoning::Levels(vec![
            ("off".into(), None),
            ("high".into(), Some("high".into()))
        ])
    );
    assert_eq!(reasoning_text(&model.reasoning), "off=,high");
    form.fields[5].set("-");
    assert_eq!(
        form.model(None, &caps.levels, &caps.modalities)
            .unwrap()
            .reasoning,
        Reasoning::Off
    );
    form.fields[2].set("12k");
    assert!(form.model(None, &caps.levels, &caps.modalities).is_err());
}

fn rendered(editor: &mut ProviderEditor, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| editor.render(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn screen(editor: &mut ProviderEditor, width: u16, height: u16) -> String {
    let buffer = rendered(editor, width, height);
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The (row, column) of the first cell of `needle`, plus the rendered rows.
fn at(buffer: &ratatui::buffer::Buffer, width: u16, height: u16, needle: &str) -> (u16, u16) {
    for y in 0..height {
        let row: String = (0..width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>();
        if let Some(byte) = row.find(needle) {
            return (y, row[..byte].chars().count() as u16);
        }
    }
    panic!("{needle:?} not rendered");
}

#[test]
fn the_api_key_hint_is_readable_and_backspace_still_edits_then_leaves() {
    for provider in [None, Some("gw")] {
        let mut editor = loaded(provider.map(|_| route()));
        focus(&mut editor, Row::Key);
        editor.key(key(KeyCode::Right));
        assert_eq!(editor.key_choice, KeyChoice::Typed);
        let shown = screen(&mut editor, 100, 30);
        assert!(shown.contains("Backspace to cancel"), "{shown}");
        assert!(!shown.contains("empty+⌫"), "{shown}");
        for (width, height) in [(44, 10), (20, 6)] {
            let narrow = screen(&mut editor, width, height);
            assert!(!narrow.contains("empty+⌫"), "{width}x{height}:\n{narrow}");
            assert!(
                narrow
                    .lines()
                    .all(|line| line.chars().count() <= usize::from(width)),
                "{width}x{height}:\n{narrow}"
            );
        }

        // A nonempty field masks its value and drops the empty-field hint.
        editor.paste("sk-synthetic-hint");
        for (width, height) in [(100, 30), (44, 10)] {
            let shown = screen(&mut editor, width, height);
            assert!(shown.contains("••••"), "{shown}");
            assert!(!shown.contains("Backspace to cancel"), "{shown}");
            assert!(!shown.contains("sk-synthetic-hint"), "{shown}");
        }
        // Backspace edits the key; only an empty field leaves typing.
        for _ in 0.."sk-synthetic-hint".len() {
            assert_eq!(editor.key(key(KeyCode::Backspace)), Step::Stay);
            assert_eq!(editor.key_choice, KeyChoice::Typed);
        }
        assert!(editor.key.is_empty());
        // Forward Delete is distinct and does not leave typing.
        assert_eq!(editor.key(key(KeyCode::Delete)), Step::Stay);
        assert_eq!(editor.key_choice, KeyChoice::Typed);
        assert_eq!(editor.key(key(KeyCode::Backspace)), Step::Stay);
        assert_eq!(
            editor.key_choice,
            if provider.is_some() {
                KeyChoice::Keep
            } else {
                KeyChoice::None
            }
        );
    }
}

#[test]
fn renders_masked_keys_and_keeps_focus_visible_when_small() {
    let mut editor = loaded(Some(route()));
    focus(&mut editor, Row::Key);
    editor.key(key(KeyCode::Right));
    editor.paste("sk-synthetic-visible");
    let wide = screen(&mut editor, 100, 30);
    assert!(wide.contains("Edit provider · gw"));
    assert!(wide.contains("••••"));
    assert!(!wide.contains("sk-synthetic"), "{wide}");
    assert!(wide.contains("X-Tenant (kept)"));
    assert!(wide.contains("+compat"));
    focus(&mut editor, Row::Save);
    for (width, height) in [(44, 10), (20, 6), (1, 1)] {
        let small = screen(&mut editor, width, height);
        if width >= 44 {
            assert!(
                small.contains("Save"),
                "focused buttons stay visible:\n{small}"
            );
        }
    }
}

#[test]
fn label_less_actions_put_the_marker_and_accent_on_their_text() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let mut editor = loaded(Some(route()));
        let (width, height) = (80, 30);

        focus(&mut editor, Row::AddModel);
        let add = rendered(&mut editor, width, height);
        let (y, x) = at(&add, width, height, "+ Add model");
        assert_eq!(add[(x - 2, y)].symbol(), "▌", "marker is adjacent");
        assert_eq!(add[(x, y)].fg, t.accent, "focused action text is accented");
        let (fetch_y, fetch_x) = at(&add, width, height, "Fetch available models");
        assert_eq!(
            add[(fetch_x, fetch_y)].fg,
            t.text,
            "other action stays text"
        );
        assert_eq!(add[(x - 2, fetch_y)].symbol(), " ", "no marker off focus");

        focus(&mut editor, Row::Fetch);
        let fetch = rendered(&mut editor, width, height);
        let (y, now) = at(&fetch, width, height, "+ Add model");
        assert_eq!(now, x, "focus moves do not shift the action text");
        assert_eq!(fetch[(x, y)].fg, t.text);
        assert_eq!(fetch[(now - 2, y)].symbol(), " ");
        let (fetch_y, fetch_x) = at(&fetch, width, height, "Fetch available models");
        assert_eq!(fetch[(fetch_x, fetch_y)].fg, t.accent);
        assert_eq!(fetch[(fetch_x - 2, fetch_y)].symbol(), "▌");

        // Model rows and the label-less destructive actions use the same
        // compact presentation; model rows no longer sit after a blank
        // label column.
        for (row, needle) in [
            (Row::Model(0), "ns/a"),
            (Row::DeleteKey, "Delete saved key…"),
            (Row::Remove, "Remove provider…"),
        ] {
            focus(&mut editor, row);
            let buffer = rendered(&mut editor, width, height);
            let (y, x) = at(&buffer, width, height, needle);
            assert_eq!(
                buffer[(x - 2, y)].symbol(),
                "▌",
                "{needle}: marker is adjacent"
            );
            assert_eq!(buffer[(x, y)].fg, t.accent, "{needle} is accented");
        }
        // The unfocused sibling model stays plain.
        focus(&mut editor, Row::Model(1));
        let buffer = rendered(&mut editor, width, height);
        let (y, x) = at(&buffer, width, height, "ns/a");
        assert_eq!(buffer[(x, y)].fg, t.text);

        // Narrow dialogs truncate the action but keep the adjacent marker
        // and never draw outside the terminal.
        focus(&mut editor, Row::Fetch);
        for (width, height) in [(44, 10), (20, 6)] {
            let buffer = rendered(&mut editor, width, height);
            let rows: Vec<String> = (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect();
            assert!(
                rows.iter().any(|row| row.contains("▌ Fetch")),
                "{width}x{height}: {rows:#?}"
            );
            assert!(
                rows.iter()
                    .all(|row| row.chars().count() <= usize::from(width)),
                "{width}x{height}: {rows:#?}"
            );
        }
    });
}

#[test]
fn an_incapable_profile_explains_and_refuses_writes() {
    let (mut editor, step) = ProviderEditor::open(None);
    let Step::Send(calls) = step else { panic!() };
    editor.apply(
        calls[0].0,
        Ok(CustomReply::Described(CustomCaps {
            capable: false,
            reason: Some("this Harness profile mounts no settings service".into()),
            ..CustomCaps::default()
        })),
    );
    assert!(screen(&mut editor, 80, 12).contains("no settings service"));
    assert_eq!(editor.key(ctrl('s')), Step::Stay);
    assert_eq!(editor.key(key(KeyCode::Esc)), Step::Close);
}

#[test]
fn clicks_focus_text_fields_and_act_on_everything_else() {
    use crate::mouse::{self, Mouse, Target};
    use std::time::{Duration, Instant};
    let mut editor = loaded(Some(route()));
    let start = Instant::now();
    let mut clicks = 0;
    // Presses `text` where it is drawn; whether Enter should follow.
    let mut click = |editor: &mut ProviderEditor, text: &str, height: u16| {
        let mut mouse = Mouse::default();
        let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
        terminal
            .draw(|frame| {
                mouse::begin();
                editor.render(frame);
                mouse.present(mouse::take(), frame.buffer_mut());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let (x, y) = (0..height)
            .find_map(|y| {
                let row: Vec<_> = (0..80).map(|x| buffer[(x, y)].symbol()).collect();
                (0..80)
                    .find(|x| row[*x..].concat().starts_with(text))
                    .map(|x| (x as u16, y))
            })
            .unwrap_or_else(|| panic!("{text} is not drawn"));
        clicks += 1;
        let at = start + Duration::from_secs(clicks);
        mouse.down(x, y, at);
        let Some(Target::Row { index, .. }) = mouse.up(x, y, at) else {
            panic!("{text} is not clickable");
        };
        editor.select_row(index)
    };
    assert!(!click(&mut editor, "Base URL", 40));
    assert_eq!(editor.focused(), Row::Url);
    assert!(!click(&mut editor, "Display name", 40));
    assert_eq!(editor.focused(), Row::Name);
    assert!(click(&mut editor, "Cancel", 40));
    assert_eq!(editor.focused(), Row::Cancel);
    assert!(click(&mut editor, "Save provider", 40));
    assert_eq!(editor.focused(), Row::Save);
    // Scrolled in a short terminal, rows still answer for themselves.
    assert!(click(&mut editor, "Save provider", 12));
    assert_eq!(editor.focused(), Row::Save);
    assert!(click(&mut editor, "ns/b", 40));
    assert_eq!(editor.focused(), Row::Model(1));
    editor.key(key(KeyCode::Enter));
    assert!(editor.form.is_some());
    assert!(!click(&mut editor, "Max output", 40));
    assert_eq!(editor.form.as_ref().unwrap().focus, 3);
    assert!(click(&mut editor, "Done", 40));
    editor.key(key(KeyCode::Enter));
    assert!(editor.form.is_none());
}
