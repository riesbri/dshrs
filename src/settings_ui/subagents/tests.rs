use super::*;
use crate::settings::{SettingsSnapshot, SubagentOutcome};
use ratatui::{Terminal, backend::TestBackend};

fn route(provider: &str, model: &str) -> ModelRoute {
    ModelRoute {
        provider: provider.into(),
        model: model.into(),
    }
}

fn flash() -> ModelRoute {
    route("cheap", "flash-4.1")
}

fn neon() -> ModelRoute {
    route("other", "vendor/neon")
}

fn models(allowed: Vec<ModelRoute>, default: Option<ModelRoute>, revision: &str) -> SubagentModels {
    SubagentModels {
        allowed,
        default,
        revision: revision.into(),
        editable: true,
        reason: None,
    }
}

fn catalog() -> Vec<ProviderModels> {
    let provider = |provider: &str, models: &[(&str, &str)]| ProviderModels {
        provider: provider.into(),
        models: models
            .iter()
            .map(|(id, name)| ((*id).into(), (*name).into()))
            .collect(),
        error: None,
    };
    vec![
        provider("big", &[("lead", "Lead")]),
        provider("cheap", &[("flash-4.1", "Flash 4.1"), ("tiny", "tiny")]),
        provider("other", &[("vendor/neon", "Neon")]),
    ]
}

fn opened(subagents: Option<SubagentModels>) -> SettingsUi {
    let (mut ui, step) = SettingsUi::open();
    let Step::Send { request_id, .. } = step else {
        panic!("open must read settings")
    };
    ui.set_models(&catalog(), ModelRead::Cached);
    ui.apply(
        request_id,
        Ok(SettingsReply::Snapshot(SettingsSnapshot {
            capable: true,
            reason: None,
            settings: Vec::new(),
            subagents,
        })),
    );
    ui
}

fn press(ui: &mut SettingsUi, code: KeyCode) -> Step {
    ui.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn typed(ui: &mut SettingsUi, text: &str) {
    for ch in text.chars() {
        assert_eq!(press(ui, KeyCode::Char(ch)), Step::Stay);
    }
}

fn saved(step: Step) -> (u64, Vec<ModelRoute>, Option<ModelRoute>, String) {
    match step {
        Step::Send {
            request_id,
            call:
                SettingsCall::Subagents {
                    allowed,
                    default,
                    revision,
                },
        } => (request_id, allowed, default, revision),
        step => panic!("expected a save, got {step:?}"),
    }
}

fn reply(ui: &mut SettingsUi, request_id: u64, outcome: SubagentOutcome) {
    let step = ui.apply(request_id, Ok(SettingsReply::Subagents(outcome)));
    assert_eq!(step, Step::Stay);
}

fn draw(ui: &SettingsUi, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui.render(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The drawn line holding `text`.
fn row(screen: &str, text: &str) -> String {
    let found = screen.lines().find(|line| line.contains(text));
    found
        .unwrap_or_else(|| panic!("no {text:?} in\n{screen}"))
        .to_owned()
}

#[test]
fn the_section_leads_the_browser_and_is_absent_where_harness_has_none() {
    let ui = opened(Some(models(vec![flash(), neon()], Some(flash()), "a")));
    let screen = draw(&ui, 100, 30);
    assert!(row(&screen, "Allowed models").contains("Flash 4.1, Neon"));
    assert!(row(&screen, "Default model").contains("Flash 4.1"));
    assert_eq!(ui.selected, Some(Row::Subagent(SubagentRow::Allowed)));

    let ui = opened(Some(models(vec![], None, "a")));
    let screen = draw(&ui, 100, 30);
    assert!(row(&screen, "Allowed models").contains("None"));
    assert!(row(&screen, "Default model").contains("Same as main session"));

    let screen = draw(&opened(None), 100, 30);
    assert!(!screen.contains("Subagents"), "{screen}");
}

#[test]
fn a_tick_shows_and_saves_at_once_against_the_state_it_replaces() {
    let mut ui = opened(Some(models(vec![], None, "r0")));
    assert_eq!(press(&mut ui, KeyCode::Enter), Step::ListModels);
    typed(&mut ui, "neon");
    let (id, allowed, default, revision) = saved(press(&mut ui, KeyCode::Enter));
    assert_eq!(
        (allowed, default, revision.as_str()),
        (vec![neon()], None, "r0")
    );
    let screen = draw(&ui, 100, 30);
    assert!(row(&screen, "Neon").contains("[✓]"), "{screen}");
    assert!(screen.contains("Saving…") && screen.contains("1 allowed"));

    // A second tick waits for the first save instead of racing it.
    assert_eq!(press(&mut ui, KeyCode::Enter), Step::Stay);
    reply(
        &mut ui,
        id,
        SubagentOutcome::Updated(models(vec![neon()], None, "r1")),
    );
    let (_, allowed, _, revision) = saved(press(&mut ui, KeyCode::Enter));
    assert_eq!((allowed, revision.as_str()), (vec![], "r1"));
}

#[test]
fn unticking_the_default_model_also_clears_the_default_and_says_so() {
    let mut ui = opened(Some(models(vec![flash(), neon()], Some(flash()), "r0")));
    press(&mut ui, KeyCode::Enter);
    let screen = draw(&ui, 100, 30);
    assert!(row(&screen, "Flash 4.1").contains("default"), "{screen}");
    let (_, allowed, default, _) = saved(press(&mut ui, KeyCode::Char(' ')));
    assert_eq!((allowed, default), (vec![neon()], None));
    let screen = draw(&ui, 100, 30);
    assert!(screen.contains("It was the default"), "{screen}");
}

#[test]
fn a_failed_or_conflicting_save_goes_back_to_what_harness_holds() {
    let mut ui = opened(Some(models(vec![], None, "r0")));
    press(&mut ui, KeyCode::Enter);
    typed(&mut ui, "neon");
    let (id, ..) = saved(press(&mut ui, KeyCode::Enter));
    ui.apply(id, Err(SettingsError::confirmed("disk full")));
    let screen = draw(&ui, 100, 30);
    assert!(row(&screen, "Neon").contains("[ ]"), "{screen}");
    assert!(screen.contains("Not saved: disk full"), "{screen}");

    let (id, ..) = saved(press(&mut ui, KeyCode::Enter));
    let elsewhere = models(vec![flash()], None, "r9");
    reply(&mut ui, id, SubagentOutcome::Conflict(elsewhere));
    let screen = draw(&ui, 100, 30);
    assert!(screen.contains("Changed in another window"), "{screen}");
    let (_, allowed, _, revision) = saved(press(&mut ui, KeyCode::Enter));
    assert_eq!((allowed, revision.as_str()), (vec![flash(), neon()], "r9"));
}

#[test]
fn the_default_is_chosen_from_allowed_models_and_returns_to_the_browser() {
    let mut ui = opened(Some(models(vec![], None, "r0")));
    press(&mut ui, KeyCode::Down);
    assert_eq!(press(&mut ui, KeyCode::Enter), Step::Stay);
    assert!(draw(&ui, 100, 30).contains("Allow a model first"));

    let mut ui = opened(Some(models(vec![flash(), neon()], Some(neon()), "r0")));
    press(&mut ui, KeyCode::Down);
    press(&mut ui, KeyCode::Enter);
    let screen = draw(&ui, 100, 30);
    assert!(row(&screen, "Neon").contains("▌ ✓"), "{screen}");
    assert!(!screen.contains("Lead"), "{screen}");
    press(&mut ui, KeyCode::PageUp);
    let (id, allowed, default, _) = saved(press(&mut ui, KeyCode::Enter));
    assert_eq!((allowed, default), (vec![flash(), neon()], None));
    let now = models(vec![flash(), neon()], None, "r1");
    reply(&mut ui, id, SubagentOutcome::Updated(now));
    let screen = draw(&ui, 100, 30);
    assert!(
        screen.contains("Default model · Same as main session"),
        "{screen}"
    );
}

#[test]
fn read_only_models_can_be_seen_but_not_opened() {
    let mut ui = opened(Some(SubagentModels {
        editable: false,
        reason: Some("Set by hand".into()),
        ..models(vec![flash()], None, "r0")
    }));
    assert_eq!(press(&mut ui, KeyCode::Enter), Step::Stay);
    let screen = draw(&ui, 100, 30);
    assert!(screen.contains("Allowed models"), "{screen}");
    assert!(screen.contains("Read-only: Set by hand"), "{screen}");
}

#[test]
fn arriving_models_keep_the_highlight_and_a_vanished_one_can_be_removed() {
    let gone = route("cheap", "retired");
    let mut ui = opened(Some(models(vec![gone.clone()], None, "r0")));
    ui.set_models(&[], ModelRead::Cached);
    press(&mut ui, KeyCode::Enter);
    let mut late = catalog();
    typed(&mut ui, "neon");
    assert!(draw(&ui, 100, 30).contains("Loading models from Harness…"));
    for _ in 0..4 {
        press(&mut ui, KeyCode::Backspace);
    }
    ui.set_models(&late[2..], ModelRead::Loading);
    press(&mut ui, KeyCode::Down);
    assert!(draw(&ui, 100, 30).contains("▌ [ ] Neon"));
    ui.set_models(&late, ModelRead::Ready);
    let screen = draw(&ui, 100, 30);
    assert!(screen.contains("▌ [ ] Neon"), "{screen}");
    assert!(row(&screen, "retired").contains("not listed now"));

    // A provider that did not answer proves nothing about its models.
    late[1].models.clear();
    late[1].error = Some("offline".into());
    ui.set_models(&late, ModelRead::Ready);
    let screen = draw(&ui, 100, 30);
    assert!(!row(&screen, "retired").contains("not listed"), "{screen}");
    assert!(screen.contains("Could not list cheap"), "{screen}");

    press(&mut ui, KeyCode::PageUp);
    let (_, allowed, ..) = saved(press(&mut ui, KeyCode::Enter));
    assert_eq!(allowed, vec![]);
}

#[test]
fn every_size_draws_the_highlighted_model() {
    let mut many = catalog();
    many[0].models = (0..80)
        .map(|index| (format!("m{index}"), format!("Model {index}")))
        .collect();
    let mut ui = opened(Some(models(vec![flash()], Some(flash()), "r0")));
    press(&mut ui, KeyCode::Enter);
    ui.set_models(&many, ModelRead::Ready);
    for _ in 0..6 {
        press(&mut ui, KeyCode::PageDown);
    }
    for (width, height) in [(120, 40), (80, 24), (44, 12), (30, 7), (10, 3), (1, 1)] {
        let screen = draw(&ui, width, height);
        if width >= 30 {
            assert!(row(&screen, "▌").contains("Model"), "{screen}");
        }
    }
}
