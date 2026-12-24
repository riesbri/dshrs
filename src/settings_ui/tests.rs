use super::*;
use crate::settings::{BaseSource, SettingSource};
use ratatui::{Terminal, backend::TestBackend};

fn view(id: SettingId, value: f64, source: SettingSource, revision: u64) -> SettingView {
    SettingView {
        id,
        value,
        base_value: 5000.0,
        base_source: BaseSource::Default,
        source,
        revision,
        editable: source != SettingSource::External,
        reason: (source == SettingSource::External)
            .then(|| "Overridden by a home patch or command-line overlay".into()),
    }
}

fn snapshot(settings: Vec<SettingView>) -> SettingsSnapshot {
    SettingsSnapshot {
        capable: true,
        reason: None,
        settings,
        subagents: None,
    }
}

fn opened() -> (SettingsUi, u64) {
    let (ui, step) = SettingsUi::open();
    let Step::Send { request_id, call } = step else {
        panic!("open must request settings")
    };
    assert_eq!(call, SettingsCall::List);
    (ui, request_id)
}

fn load(ui: &mut SettingsUi, settings: Vec<SettingView>) {
    let request_id = ui.pending.as_ref().unwrap().request_id;
    assert_eq!(
        ui.apply(request_id, Ok(SettingsReply::Snapshot(snapshot(settings)))),
        Step::Stay
    );
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn typed(ui: &mut SettingsUi, text: &str) {
    for ch in text.chars() {
        assert_eq!(ui.key(key(KeyCode::Char(ch))), Step::Stay);
    }
}

fn draw(ui: &SettingsUi, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui.render(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

fn flat(rows: &[String]) -> String {
    rows.join(" ")
        .replace(['│', '╭', '╮', '╰', '╯', '─'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn send_step(step: Step) -> (u64, SettingsAction) {
    let Step::Send { request_id, call } = step else {
        panic!("expected a settings request, got {step:?}")
    };
    let SettingsCall::Update { action, .. } = call else {
        panic!("expected update call")
    };
    (request_id, action)
}

#[test]
fn open_is_lazy_and_renders_a_loading_browser() {
    let (ui, request_id) = opened();
    assert!(ui.awaits(request_id));
    assert!(matches!(ui.status, Status::Loading));
    assert!(ui.entries.is_empty());
    assert!(matches!(ui.mode, Mode::Browse));
    let rows = draw(&ui, 80, 24);
    let text = flat(&rows);
    assert!(text.contains("Settings"), "{rows:#?}");
    assert!(text.contains("Search settings…"), "{rows:#?}");
    assert!(text.contains("Reading settings from Harness…"), "{rows:#?}");
    assert!(text.contains("enter change"), "{rows:#?}");
    assert!(text.contains("esc close"), "{rows:#?}");
}

#[test]
fn browser_shows_exact_values_sources_categories_and_filters() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![
            view(
                SettingId::DeepSeekApiKeyModelTimeout,
                5000.0,
                SettingSource::Default,
                0,
            ),
            view(
                SettingId::DeepSeekAccountModelTimeout,
                1234.5,
                SettingSource::User,
                2,
            ),
        ],
    );
    let rows = draw(&ui, 90, 30);
    let text = flat(&rows);
    assert!(text.contains("Providers"), "{rows:#?}");
    assert_eq!(
        text.matches("Model discovery timeout").count(),
        2,
        "{rows:#?}"
    );
    assert!(text.contains("DeepSeek · API key"), "{rows:#?}");
    assert!(text.contains("DeepSeek · Account"), "{rows:#?}");
    assert!(text.contains("5,000 ms"), "{rows:#?}");
    assert!(text.contains("1,234.5 ms"), "{rows:#?}");
    assert!(text.contains("Default"), "{rows:#?}");
    assert!(text.contains("Custom"), "{rows:#?}");
    assert!(
        text.contains("Shorter waits reduce startup delays"),
        "{rows:#?}"
    );
    assert!(
        text.contains("takes effect on the next launch"),
        "{rows:#?}"
    );

    ui.paste("deepseek account");
    let rows = draw(&ui, 90, 30);
    let text = flat(&rows);
    assert!(text.contains("DeepSeek · Account"), "{rows:#?}");
    assert!(!text.contains("DeepSeek · API key"), "{rows:#?}");
    assert_eq!(
        ui.selected,
        Some(Row::Setting(SettingId::DeepSeekAccountModelTimeout))
    );

    // Category filtering is independent of the setting name.
    for _ in 0.."deepseek account".len() {
        ui.key(key(KeyCode::Backspace));
    }
    typed(&mut ui, "providers");
    let text = flat(&draw(&ui, 90, 30));
    assert!(text.contains("DeepSeek · API key"));
    assert!(text.contains("DeepSeek · Account"));
    assert!(!text.contains("No settings match"));

    ui.paste("zzzz");
    let rows = draw(&ui, 90, 30);
    assert!(
        flat(&rows).contains("No settings match this search."),
        "{rows:#?}"
    );
    assert_eq!(ui.selected, None);
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert!(matches!(ui.mode, Mode::Browse));
}

#[test]
fn editor_preserves_query_and_selection_and_esc_steps_back() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![
            view(
                SettingId::DeepSeekApiKeyModelTimeout,
                5000.0,
                SettingSource::Default,
                0,
            ),
            view(
                SettingId::DeepSeekAccountModelTimeout,
                1234.5,
                SettingSource::User,
                2,
            ),
        ],
    );
    ui.paste("account");
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    let rows = draw(&ui, 90, 30);
    let text = flat(&rows);
    assert!(text.contains("DeepSeek · Account"), "{rows:#?}");
    assert!(text.contains("Current: 1,234.5 ms · Custom"), "{rows:#?}");
    assert!(text.contains("Current custom value"), "{rows:#?}");
    assert!(text.contains("Default"), "{rows:#?}");
    assert!(text.contains("5,000 ms · Harness default"), "{rows:#?}");
    assert!(text.contains("300 ms"), "{rows:#?}");
    assert!(text.contains("Fast fallback"), "{rows:#?}");
    assert!(text.contains("2,000 ms"), "{rows:#?}");
    assert!(text.contains("Patient discovery"), "{rows:#?}");
    assert!(text.contains("✓ custom"), "{rows:#?}");
    assert!(
        text.contains("Affects model discovery, not inference timeouts"),
        "{rows:#?}"
    );
    assert!(text.contains("enter apply"), "{rows:#?}");
    assert!(text.contains("esc back"), "{rows:#?}");
    // Current custom row is initially focused.
    assert!(
        rows.iter().any(|row| row.contains("Current custom value"))
            && rows.iter().any(|row| row.contains("▌")),
        "{rows:#?}"
    );

    assert_eq!(ui.key(key(KeyCode::Esc)), Step::Stay);
    assert!(matches!(ui.mode, Mode::Browse));
    assert_eq!(ui.query.text(), "account");
    assert_eq!(
        ui.selected,
        Some(Row::Setting(SettingId::DeepSeekAccountModelTimeout))
    );
    let text = flat(&draw(&ui, 90, 30));
    assert!(text.contains("DeepSeek · Account"));
    assert!(!text.contains("DeepSeek · API key"));
    assert_eq!(ui.key(key(KeyCode::Esc)), Step::Close);
}

#[test]
fn selecting_a_preset_sends_one_revisioned_update_and_duplicate_enter_is_inert() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![view(
            SettingId::DeepSeekApiKeyModelTimeout,
            5000.0,
            SettingSource::Default,
            3,
        )],
    );
    ui.paste("api");
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    // Default is focused; move to 300 ms.
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    let step = ui.key(key(KeyCode::Enter));
    let (request_id, action) = send_step(step);
    assert_eq!(action, SettingsAction::Set(300.0));
    assert_eq!(
        ui.pending.as_ref().map(|pending| pending.request_id),
        Some(request_id)
    );
    // A second Enter before the reply must not send or mutate anything.
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert_eq!(
        ui.pending.as_ref().map(|pending| pending.request_id),
        Some(request_id)
    );
    assert!(flat(&draw(&ui, 80, 24)).contains("Applying…"));
    let updated = view(
        SettingId::DeepSeekApiKeyModelTimeout,
        300.0,
        SettingSource::User,
        4,
    );
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::Updated {
                setting: Some(updated.clone()),
            }))
        ),
        Step::Stay
    );
    assert!(ui.pending.is_none());
    assert!(matches!(ui.mode, Mode::Browse));
    assert_eq!(ui.query.text(), "api");
    assert_eq!(
        ui.selected,
        Some(Row::Setting(SettingId::DeepSeekApiKeyModelTimeout))
    );
    assert_eq!(
        ui.entry(SettingId::DeepSeekApiKeyModelTimeout),
        Some(&updated)
    );
    let text = flat(&draw(&ui, 80, 24));
    assert!(
        text.contains("Updated DeepSeek · API key · 300 ms · Custom"),
        "{text}"
    );
    assert!(text.contains("300 ms"));
}

#[test]
fn reset_unsets_a_user_override_and_inherited_or_default_values_are_not_reset() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![view(
            SettingId::DeepSeekApiKeyModelTimeout,
            500.0,
            SettingSource::User,
            2,
        )],
    );
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    // 500 ms preset is focused; Default is two rows above.
    assert_eq!(ui.key(key(KeyCode::Up)), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::Up)), Step::Stay);
    let (request_id, action) = send_step(ui.key(key(KeyCode::Enter)));
    assert_eq!(action, SettingsAction::Reset);
    assert_eq!(
        ui.pending.as_ref().map(|pending| pending.request_id),
        Some(request_id)
    );
    let restored = view(
        SettingId::DeepSeekApiKeyModelTimeout,
        5000.0,
        SettingSource::Default,
        3,
    );
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::Updated {
                setting: Some(restored.clone()),
            }))
        ),
        Step::Stay
    );
    assert_eq!(
        ui.entry(SettingId::DeepSeekApiKeyModelTimeout),
        Some(&restored)
    );
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert!(flat(&draw(&ui, 80, 24)).contains("Already using Harness default"));

    let (mut inherited, _) = opened();
    let mut inherited_view = view(
        SettingId::DeepSeekAccountModelTimeout,
        4000.0,
        SettingSource::Inherited,
        0,
    );
    inherited_view.base_value = 4000.0;
    inherited_view.base_source = BaseSource::Inherited;
    load(&mut inherited, vec![inherited_view]);
    assert_eq!(inherited.key(key(KeyCode::Enter)), Step::Stay);
    let text = flat(&draw(&inherited, 80, 24));
    assert!(text.contains("Inherited"), "{text}");
    assert!(text.contains("4,000 ms · inherited value"), "{text}");
    assert_eq!(inherited.key(key(KeyCode::Enter)), Step::Stay);
    assert!(matches!(inherited.mode, Mode::Browse));
    assert!(flat(&draw(&inherited, 80, 24)).contains("Inherited value cannot be reset here"));
}

#[test]
fn neutral_external_reason_is_rendered_without_a_definitive_overlay_claim() {
    let (mut ui, _) = opened();
    let mut external = view(ACCOUNT, 5000.0, SettingSource::External, 0);
    external.reason = Some(
            "Profile changed externally or overridden by a home patch/command-line overlay; reopening the window may be required".into(),
        );
    load(&mut ui, vec![external]);
    let text = flat(&draw(&ui, 90, 30));
    assert!(text.contains("External"), "{text}");
    assert!(
        text.contains(&format!("Read-only: {}", EXTERNAL_REASON_FALLBACK)),
        "{text}"
    );
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert!(matches!(ui.mode, Mode::Browse));
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert!(
        ui.notice
            .as_ref()
            .is_some_and(|(message, _)| { message.contains("Profile changed externally") })
    );

    let (mut fallback, _) = opened();
    let mut unnamed = view(ACCOUNT, 5000.0, SettingSource::External, 0);
    unnamed.reason = None;
    load(&mut fallback, vec![unnamed]);
    let text = flat(&draw(&fallback, 90, 30));
    assert!(text.contains("External"), "{text}");
    assert!(
        text.contains(&format!("Read-only: {EXTERNAL_REASON_FALLBACK}")),
        "{text}"
    );
}

#[test]
fn read_only_entries_never_open_the_editor() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![view(
            SettingId::DeepSeekAccountModelTimeout,
            777.0,
            SettingSource::External,
            1,
        )],
    );
    let text = flat(&draw(&ui, 80, 24));
    assert!(text.contains("External"), "{text}");
    assert!(
        text.contains("Read-only: Overridden by a home patch or command-line overlay"),
        "{text}"
    );
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert!(matches!(ui.mode, Mode::Browse));
    assert!(ui.pending.is_none());
    assert!(
        ui.notice
            .as_ref()
            .is_some_and(|(message, _)| message.contains("Read-only"))
    );
}

#[test]
fn loading_failure_unavailable_and_refresh_are_graceful() {
    let (mut ui, request_id) = opened();
    assert_eq!(
        ui.apply(
            request_id,
            Err(SettingsError::confirmed("bridge not connected"))
        ),
        Step::Stay
    );
    let text = flat(&draw(&ui, 80, 24));
    assert!(
        text.contains("Could not read settings: bridge not connected"),
        "{text}"
    );
    assert!(text.contains("f5 retry"), "{text}");
    let Step::Send { request_id, call } = ui.key(key(KeyCode::F(5))) else {
        panic!("retry must request a read")
    };
    assert_eq!(call, SettingsCall::List);
    ui.apply(
        request_id,
        Ok(SettingsReply::Snapshot(SettingsSnapshot {
            capable: false,
            reason: Some("This Harness profile mounts no settings service".into()),
            subagents: None,
            settings: Vec::new(),
        })),
    );
    let text = flat(&draw(&ui, 80, 24));
    assert!(
        text.contains("Settings unavailable: This Harness profile mounts no settings service"),
        "{text}"
    );
    assert!(text.contains("esc close"));

    let Step::Send { request_id, call } = ui.key(key(KeyCode::F(5))) else {
        panic!("retry must request a read")
    };
    assert_eq!(call, SettingsCall::List);
    ui.apply(
        request_id,
        Ok(SettingsReply::Snapshot(SettingsSnapshot {
            capable: true,
            reason: Some("No reviewed settings are active in this Harness profile".into()),
            subagents: None,
            settings: Vec::new(),
        })),
    );
    let text = flat(&draw(&ui, 80, 24));
    assert!(text.contains("No reviewed settings are active"), "{text}");

    let Step::Send { request_id, call } = ui.key(key(KeyCode::F(5))) else {
        panic!("refresh must request a read")
    };
    assert_eq!(call, SettingsCall::List);
    ui.apply(
        request_id,
        Ok(SettingsReply::Snapshot(snapshot(vec![
            view(
                SettingId::DeepSeekApiKeyModelTimeout,
                5000.0,
                SettingSource::Default,
                0,
            ),
            view(
                SettingId::DeepSeekAccountModelTimeout,
                500.0,
                SettingSource::User,
                1,
            ),
        ]))),
    );
    ui.paste("account");
    assert_eq!(
        ui.selected,
        Some(Row::Setting(SettingId::DeepSeekAccountModelTimeout))
    );
    let Step::Send {
        request_id: refresh_id,
        call,
    } = ui.key(key(KeyCode::F(5)))
    else {
        panic!("refresh must request a read")
    };
    assert_eq!(call, SettingsCall::List);
    assert_eq!(
        ui.apply(refresh_id, Err(SettingsError::confirmed("bridge busy"))),
        Step::Stay
    );
    // Existing rows, query and selection survive a refresh failure.
    assert!(matches!(ui.status, Status::Ready { .. }));
    assert_eq!(ui.query.text(), "account");
    assert_eq!(
        ui.selected,
        Some(Row::Setting(SettingId::DeepSeekAccountModelTimeout))
    );
    assert!(flat(&draw(&ui, 80, 24)).contains("Could not refresh settings: bridge busy"));
}

#[test]
fn conflict_refreshes_without_retrying_and_failed_writes_keep_editor_state() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![view(
            SettingId::DeepSeekApiKeyModelTimeout,
            500.0,
            SettingSource::User,
            2,
        )],
    );
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    // 500 focused, Down -> 750.
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    let (request_id, action) = send_step(ui.key(key(KeyCode::Enter)));
    assert_eq!(action, SettingsAction::Set(750.0));
    let current = view(
        SettingId::DeepSeekApiKeyModelTimeout,
        750.0,
        SettingSource::User,
        5,
    );
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::Conflict {
                revision: Some(5),
                setting: Some(current.clone()),
            }))
        ),
        Step::Stay
    );
    assert!(ui.pending.is_none());
    assert!(matches!(ui.mode, Mode::Browse));
    assert_eq!(
        ui.entry(SettingId::DeepSeekApiKeyModelTimeout),
        Some(&current)
    );
    let text = flat(&draw(&ui, 80, 24));
    assert!(
        text.contains("Setting changed elsewhere; refreshed current value"),
        "{text}"
    );
    assert!(text.contains("750 ms"), "{text}");

    // Failed confirmed write keeps the selector and choice, with an inline error.
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::Up)), Step::Stay);
    let (request_id, action) = send_step(ui.key(key(KeyCode::Enter)));
    assert_eq!(action, SettingsAction::Set(500.0));
    assert_eq!(
        ui.apply(
            request_id,
            Err(SettingsError::confirmed(
                "Harness could not update this setting"
            ))
        ),
        Step::Stay
    );
    assert!(matches!(ui.mode, Mode::Edit(_)));
    let text = flat(&draw(&ui, 80, 24));
    assert!(
        text.contains("Could not update setting: Harness could not update this setting"),
        "{text}"
    );
    assert!(text.contains("Current: 750 ms · Custom"), "{text}");
    // The user may retry explicitly; nothing is sent automatically.
    assert_eq!(ui.pending, None);
    let (retry_id, action) = send_step(ui.key(key(KeyCode::Enter)));
    assert_eq!(action, SettingsAction::Set(500.0));
    assert_eq!(
        ui.apply(
            retry_id,
            Err(SettingsError::unconfirmed("bridge timed out"))
        ),
        Step::Stay
    );
    assert!(matches!(ui.mode, Mode::Edit(_)));
    assert!(flat(&draw(&ui, 80, 24)).contains("Update unconfirmed"));
}

#[test]
fn read_only_and_unavailable_write_outcomes_update_the_browser() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![view(
            SettingId::DeepSeekApiKeyModelTimeout,
            500.0,
            SettingSource::User,
            2,
        )],
    );
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    // 500 focused; Down -> 750.
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    let (request_id, _) = send_step(ui.key(key(KeyCode::Enter)));
    let mut locked = view(
        SettingId::DeepSeekApiKeyModelTimeout,
        777.0,
        SettingSource::External,
        3,
    );
    locked.reason = Some("Overridden by a home patch or command-line overlay".into());
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::ReadOnly {
                reason: "Overridden by a home patch or command-line overlay".into(),
                setting: Some(locked.clone()),
            }))
        ),
        Step::Stay
    );
    assert!(matches!(ui.mode, Mode::Browse));
    let entry = ui.entry(SettingId::DeepSeekApiKeyModelTimeout).unwrap();
    assert_eq!(entry.source, SettingSource::External);
    assert!(!entry.editable);
    let text = flat(&draw(&ui, 80, 24));
    assert!(
        text.contains("Read-only: Overridden by a home patch or command-line overlay"),
        "{text}"
    );

    let (mut gone, _) = opened();
    load(
        &mut gone,
        vec![view(
            SettingId::DeepSeekAccountModelTimeout,
            300.0,
            SettingSource::User,
            1,
        )],
    );
    assert_eq!(gone.key(key(KeyCode::Enter)), Step::Stay);
    // 300 focused; Up -> Default, Down -> 300, Down -> 500.
    assert_eq!(gone.key(key(KeyCode::Down)), Step::Stay);
    let (request_id, _) = send_step(gone.key(key(KeyCode::Enter)));
    assert_eq!(
        gone.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::Unavailable {
                reason: "This setting is not active in this Harness profile".into(),
            }))
        ),
        Step::Stay
    );
    assert!(gone.entries.is_empty());
    assert!(flat(&draw(&gone, 80, 24)).contains("Setting unavailable: This setting is not active"));
}

#[test]
fn late_and_foreign_replies_are_ignored_and_abandon_reports_only_writes() {
    let (mut ui, request_id) = opened();
    assert_eq!(
        ui.apply(request_id + 100, Err(SettingsError::confirmed("stale"))),
        Step::Stay
    );
    assert!(ui.awaits(request_id));
    assert_eq!(ui.abandon(), None);
    assert!(!ui.awaits(request_id));
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Snapshot(snapshot(vec![view(
                SettingId::DeepSeekApiKeyModelTimeout,
                5000.0,
                SettingSource::Default,
                0,
            )])))
        ),
        Step::Stay
    );
    assert!(ui.entries.is_empty());

    let (mut write, _) = opened();
    load(
        &mut write,
        vec![view(
            SettingId::DeepSeekApiKeyModelTimeout,
            5000.0,
            SettingSource::Default,
            0,
        )],
    );
    assert_eq!(write.key(key(KeyCode::Enter)), Step::Stay);
    assert_eq!(write.key(key(KeyCode::Down)), Step::Stay);
    let (write_id, _) = send_step(write.key(key(KeyCode::Enter)));
    assert_eq!(write.abandon(), Some(write_id));
    assert_eq!(
        write.apply(
            write_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::Updated {
                setting: Some(view(
                    SettingId::DeepSeekApiKeyModelTimeout,
                    300.0,
                    SettingSource::User,
                    1,
                )),
            }))
        ),
        Step::Stay
    );
    assert_eq!(
        write
            .entry(SettingId::DeepSeekApiKeyModelTimeout)
            .unwrap()
            .value,
        5000.0
    );
}

const API: SettingId = SettingId::DeepSeekApiKeyModelTimeout;
const ACCOUNT: SettingId = SettingId::DeepSeekAccountModelTimeout;

fn two_settings_ui() -> SettingsUi {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![
            view(API, 5000.0, SettingSource::Default, 0),
            view(ACCOUNT, 1234.5, SettingSource::User, 2),
        ],
    );
    ui.paste("model discovery");
    ui
}

fn begin_api_set(ui: &mut SettingsUi, value: f64) -> u64 {
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    loop {
        let action = match &ui.mode {
            Mode::Edit(edit) => edit.choices[edit.selected].action.clone(),
            Mode::Browse | Mode::Models(_) => panic!("expected editor"),
        };
        if action == ChoiceAction::Set(value) {
            break;
        }
        assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    }
    let (request_id, action) = send_step(ui.key(key(KeyCode::Enter)));
    assert_eq!(action, SettingsAction::Set(value));
    request_id
}

#[test]
fn unavailable_write_after_escape_and_navigation_removes_only_submitted_setting() {
    let mut ui = two_settings_ui();
    assert_eq!(ui.selected, Some(Row::Setting(API)));
    let request_id = begin_api_set(&mut ui, 300.0);
    assert_eq!(ui.key(key(KeyCode::Esc)), Step::Stay);
    assert!(matches!(ui.mode, Mode::Browse));
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::Unavailable {
                reason: "not active here".into(),
            }))
        ),
        Step::Stay
    );
    assert!(ui.pending.is_none());
    assert_eq!(ui.entry(API), None);
    assert_eq!(ui.entry(ACCOUNT).map(|entry| entry.value), Some(1234.5));
    assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
    let text = flat(&draw(&ui, 90, 30));
    assert!(
        text.contains("Setting unavailable: not active here"),
        "{text}"
    );
    assert!(text.contains("DeepSeek · Account"), "{text}");
    assert!(!text.contains("DeepSeek · API key"), "{text}");
}

#[test]
fn read_only_fallback_after_navigation_marks_only_submitted_setting() {
    let mut ui = two_settings_ui();
    let request_id = begin_api_set(&mut ui, 300.0);
    assert_eq!(ui.key(key(KeyCode::Esc)), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::ReadOnly {
                reason: "Overridden by overlay".into(),
                setting: None,
            }))
        ),
        Step::Stay
    );
    let api = ui.entry(API).unwrap();
    assert_eq!(api.source, SettingSource::External);
    assert!(!api.editable);
    assert_eq!(api.reason.as_deref(), Some("Overridden by overlay"));
    let account = ui.entry(ACCOUNT).unwrap();
    assert_eq!(account.source, SettingSource::User);
    assert!(account.editable);
    assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
    assert!(flat(&draw(&ui, 90, 30)).contains("Read-only: Overridden by overlay"));
}

#[test]
fn write_outcomes_after_navigation_update_only_the_original_row() {
    for (outcome, expected) in [
        (
            SettingsOutcome::Updated {
                setting: Some(view(API, 300.0, SettingSource::User, 4)),
            },
            view(API, 300.0, SettingSource::User, 4),
        ),
        (
            SettingsOutcome::Unchanged {
                setting: view(API, 5000.0, SettingSource::Default, 0),
            },
            view(API, 5000.0, SettingSource::Default, 0),
        ),
        (
            SettingsOutcome::Conflict {
                revision: Some(4),
                setting: Some(view(API, 750.0, SettingSource::User, 4)),
            },
            view(API, 750.0, SettingSource::User, 4),
        ),
    ] {
        let mut ui = two_settings_ui();
        let request_id = begin_api_set(&mut ui, 300.0);
        assert_eq!(ui.key(key(KeyCode::Esc)), Step::Stay);
        assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
        assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
        let account_before = ui.entry(ACCOUNT).cloned();
        assert_eq!(
            ui.apply(request_id, Ok(SettingsReply::Outcome(outcome))),
            Step::Stay
        );
        assert!(matches!(ui.mode, Mode::Browse));
        assert_eq!(ui.entry(ACCOUNT).cloned(), account_before);
        assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
        assert_eq!(ui.entry(API), Some(&expected));
    }
}

#[test]
fn mismatched_outcome_setting_is_rejected_without_touching_rows() {
    let mut ui = two_settings_ui();
    let request_id = begin_api_set(&mut ui, 300.0);
    assert_eq!(ui.key(key(KeyCode::Esc)), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    let api_before = ui.entry(API).cloned();
    let account_before = ui.entry(ACCOUNT).cloned();
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::Updated {
                setting: Some(view(ACCOUNT, 300.0, SettingSource::User, 3)),
            }))
        ),
        Step::Stay
    );
    assert!(ui.pending.is_none());
    assert_eq!(ui.entry(API).cloned(), api_before);
    assert_eq!(ui.entry(ACCOUNT).cloned(), account_before);
    assert!(
        ui.notice
            .as_ref()
            .is_some_and(|(message, _)| message.contains("Could not update setting"))
    );
}

#[test]
fn refresh_failure_preserves_rows_query_selection_and_pending_clears_for_retry() {
    let mut ui = two_settings_ui();
    assert_eq!(ui.query.text(), "model discovery");
    assert_eq!(ui.selected, Some(Row::Setting(API)));
    let Step::Send {
        request_id: refresh_id,
        call,
    } = ui.key(key(KeyCode::F(5)))
    else {
        panic!("refresh must request a read")
    };
    assert_eq!(call, SettingsCall::List);
    // A duplicate refresh while the read is pending is inert.
    assert_eq!(ui.key(key(KeyCode::F(5))), Step::Stay);
    assert_eq!(
        ui.apply(refresh_id, Err(SettingsError::confirmed("bridge busy"))),
        Step::Stay
    );
    assert!(ui.pending.is_none());
    assert!(matches!(ui.status, Status::Ready { .. }));
    assert_eq!(ui.query.text(), "model discovery");
    assert_eq!(ui.selected, Some(Row::Setting(API)));
    assert_eq!(ui.entries.len(), 2);
    let text = flat(&draw(&ui, 90, 30));
    assert!(
        text.contains("Could not refresh settings: bridge busy"),
        "{text}"
    );
    assert!(text.contains("5,000 ms"), "{text}");
    // Retry is not blocked by a stuck pending state.
    let Step::Send {
        request_id: retry_id,
        call,
    } = ui.key(key(KeyCode::F(5)))
    else {
        panic!("retry must request a read")
    };
    assert_eq!(call, SettingsCall::List);
    assert_ne!(retry_id, refresh_id);
    assert_eq!(
        ui.apply(
            retry_id,
            Ok(SettingsReply::Snapshot(snapshot(vec![
                view(API, 750.0, SettingSource::User, 3),
                view(ACCOUNT, 1234.5, SettingSource::User, 2),
            ])))
        ),
        Step::Stay
    );
    assert_eq!(ui.query.text(), "model discovery");
    assert_eq!(ui.selected, Some(Row::Setting(API)));
    assert_eq!(ui.entry(API).unwrap().value, 750.0);
}

#[test]
fn refresh_with_unavailable_capability_clears_rows_honestly() {
    let mut ui = two_settings_ui();
    let Step::Send {
        request_id: refresh_id,
        call,
    } = ui.key(key(KeyCode::F(5)))
    else {
        panic!("refresh must request a read")
    };
    assert_eq!(call, SettingsCall::List);
    assert_eq!(ui.entries.len(), 2);
    assert_eq!(
        ui.apply(
            refresh_id,
            Ok(SettingsReply::Snapshot(SettingsSnapshot {
                capable: false,
                reason: Some("settings service unmounted".into()),
                subagents: None,
                settings: Vec::new(),
            }))
        ),
        Step::Stay
    );
    assert!(ui.entries.is_empty());
    assert!(matches!(ui.status, Status::Unavailable(_)));
    assert_eq!(ui.selected, None);
    assert!(ui.pending.is_none());
    let text = flat(&draw(&ui, 90, 30));
    assert!(
        text.contains("Settings unavailable: settings service unmounted"),
        "{text}"
    );
    let Step::Send {
        request_id: retry_id,
        call,
    } = ui.key(key(KeyCode::F(5)))
    else {
        panic!("retry must request a read")
    };
    assert_eq!(call, SettingsCall::List);
    assert_ne!(retry_id, refresh_id);
}

#[test]
fn updated_or_conflict_without_setting_refreshes_while_keeping_loaded_rows() {
    for outcome in [
        SettingsOutcome::Updated { setting: None },
        SettingsOutcome::Conflict {
            revision: None,
            setting: None,
        },
    ] {
        let mut ui = two_settings_ui();
        let request_id = begin_api_set(&mut ui, 300.0);
        assert_eq!(ui.key(key(KeyCode::Esc)), Step::Stay);
        assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
        let Step::Send {
            request_id: refresh_id,
            call,
        } = ui.apply(request_id, Ok(SettingsReply::Outcome(outcome)))
        else {
            panic!("outcome without setting must refresh")
        };
        assert_eq!(call, SettingsCall::List);
        assert_eq!(ui.query.text(), "model discovery");
        assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
        assert_eq!(ui.entries.len(), 2);
        assert!(matches!(ui.status, Status::Ready { .. }));
        assert_eq!(
            ui.apply(refresh_id, Err(SettingsError::confirmed("refresh failed"))),
            Step::Stay
        );
        assert!(ui.pending.is_none());
        assert_eq!(ui.query.text(), "model discovery");
        assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
        assert_eq!(ui.entries.len(), 2);
        let text = flat(&draw(&ui, 90, 30));
        assert!(
            text.contains("Could not refresh settings: refresh failed"),
            "{text}"
        );
        assert!(text.contains("DeepSeek · Account"), "{text}");
        assert!(text.contains("DeepSeek · API key"), "{text}");
    }
}

#[test]
fn pending_write_freezes_selector_navigation_and_retry_sends_submitted_value() {
    let (mut ui, _) = opened();
    load(&mut ui, vec![view(API, 5000.0, SettingSource::Default, 0)]);
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    let submitted = ui.mode.choice_action(ui.edit_selected()).unwrap();
    assert_eq!(submitted, ChoiceAction::Set(300.0));
    let (request_id, action) = send_step(ui.key(key(KeyCode::Enter)));
    assert_eq!(action, SettingsAction::Set(300.0));
    let selected_before = ui.edit_selected();
    for code in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::PageUp,
        KeyCode::PageDown,
    ] {
        assert_eq!(ui.key(key(code)), Step::Stay, "{code:?}");
        assert_eq!(ui.edit_selected(), selected_before, "{code:?}");
        assert_eq!(
            ui.mode.choice_action(selected_before),
            Some(ChoiceAction::Set(300.0))
        );
    }
    assert!(flat(&draw(&ui, 80, 24)).contains("Applying…"));
    assert_eq!(
        ui.apply(request_id, Err(SettingsError::confirmed("write failed"))),
        Step::Stay
    );
    assert!(ui.pending.is_none());
    assert!(matches!(ui.mode, Mode::Edit(_)));
    assert_eq!(ui.edit_selected(), selected_before);
    let (retry_id, action) = send_step(ui.key(key(KeyCode::Enter)));
    assert_ne!(retry_id, request_id);
    assert_eq!(action, SettingsAction::Set(300.0));
}

#[test]
fn escape_while_write_pending_returns_to_browser_and_finishes_cleanly() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![
            view(API, 5000.0, SettingSource::Default, 0),
            view(ACCOUNT, 1234.5, SettingSource::User, 2),
        ],
    );
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    let (request_id, _) = send_step(ui.key(key(KeyCode::Enter)));
    assert_eq!(ui.key(key(KeyCode::Esc)), Step::Stay);
    assert!(matches!(ui.mode, Mode::Browse));
    assert!(ui.awaits(request_id));
    // Browser actions that would start another request stay inert.
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::F(5))), Step::Stay);
    assert_eq!(ui.key(key(KeyCode::Down)), Step::Stay);
    assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
    assert_eq!(
        ui.apply(request_id, Err(SettingsError::confirmed("write failed"))),
        Step::Stay
    );
    assert!(ui.pending.is_none());
    assert!(matches!(ui.mode, Mode::Browse));
    assert_eq!(ui.entries.len(), 2);
    assert!(
        ui.notice
            .as_ref()
            .is_some_and(|(message, _)| message.contains("Could not update setting"))
    );
    let Step::Send { call, .. } = ui.key(key(KeyCode::F(5))) else {
        panic!("retry must request a read")
    };
    assert_eq!(call, SettingsCall::List);
}

#[test]
fn search_uses_stable_metadata_across_source_changes() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![
            view(API, 5000.0, SettingSource::Default, 0),
            view(ACCOUNT, 1234.5, SettingSource::User, 2),
        ],
    );
    // Source labels are mutable presentation state; searching them would
    // make rows vanish as soon as an edit changes Default to Custom.
    ui.paste("default");
    assert!(ui.visible_ids().is_empty());
    assert_eq!(ui.selected, None);
    let text = flat(&draw(&ui, 90, 30));
    assert!(text.contains("No settings match this search."), "{text}");
    for _ in 0.."default".len() {
        ui.key(key(KeyCode::Backspace));
    }
    ui.paste("custom");
    assert!(ui.visible_ids().is_empty());
    assert_eq!(ui.selected, None);
    for _ in 0.."custom".len() {
        ui.key(key(KeyCode::Backspace));
    }

    ui.paste("bundled");
    assert_eq!(ui.visible_ids(), vec![API, ACCOUNT]);
    assert_eq!(ui.selected, Some(Row::Setting(API)));
    let request_id = begin_api_set(&mut ui, 300.0);
    let updated = view(API, 300.0, SettingSource::User, 4);
    assert_eq!(
        ui.apply(
            request_id,
            Ok(SettingsReply::Outcome(SettingsOutcome::Updated {
                setting: Some(updated.clone()),
            }))
        ),
        Step::Stay
    );
    assert_eq!(ui.query.text(), "bundled");
    assert_eq!(ui.visible_ids(), vec![API, ACCOUNT]);
    assert_eq!(ui.selected, Some(Row::Setting(API)));
    assert_eq!(ui.entry(API), Some(&updated));
    let text = flat(&draw(&ui, 90, 30));
    assert!(text.contains("DeepSeek · API key"), "{text}");
    assert!(text.contains("DeepSeek · Account"), "{text}");
    assert!(!text.contains("No settings match"), "{text}");

    // Stable name/provider/category descriptors still filter.
    for _ in 0.."bundled".len() {
        ui.key(key(KeyCode::Backspace));
    }
    ui.paste("providers");
    assert_eq!(ui.visible_ids(), vec![API, ACCOUNT]);
    for _ in 0.."providers".len() {
        ui.key(key(KeyCode::Backspace));
    }
    ui.paste("account");
    assert_eq!(ui.visible_ids(), vec![ACCOUNT]);
    assert_eq!(ui.selected, Some(Row::Setting(ACCOUNT)));
}

#[test]
fn narrow_terminals_keep_effective_values_and_reachable_consequences() {
    let (mut browser, _) = opened();
    load(
        &mut browser,
        vec![
            view(API, 5000.0, SettingSource::Default, 0),
            view(ACCOUNT, 1234.5, SettingSource::User, 2),
        ],
    );
    let (mut editor, _) = opened();
    load(
        &mut editor,
        vec![view(ACCOUNT, 1234.5, SettingSource::User, 2)],
    );
    assert_eq!(editor.key(key(KeyCode::Enter)), Step::Stay);
    let consequences = [
        "Shorter waits",
        "timeouts fall back",
        "bundled model",
        "model discovery",
        "inference timeouts",
        "next launch",
    ];
    for palette in ["plain", "tide", "ember", "paper", "contrast"] {
        crate::theme::with_test_palette(palette, || {
            for width in [44, 40, 30, 24] {
                for height in [20, 16, 12] {
                    let label = format!("{palette} {width}x{height}");
                    let rows = draw(&browser, width, height);
                    assert_eq!(rows.len(), usize::from(height), "{label}");
                    let text = flat(&rows);
                    assert!(text.contains("5,000 ms"), "{label} browser: {rows:#?}");
                    assert!(text.contains("1,234.5 ms"), "{label} browser: {rows:#?}");
                    let states = detail_scroll_states(&mut browser, width, height);
                    for phrase in consequences {
                        assert!(
                            states.iter().any(|state| state.contains(phrase)),
                            "{label} browser missing {phrase:?}: {states:#?}"
                        );
                    }
                    assert_eq!(browser.selected, Some(Row::Setting(API)));
                    assert_eq!(browser.query.text(), "");

                    let rows = draw(&editor, width, height);
                    assert_eq!(rows.len(), usize::from(height), "{label}");
                    let text = flat(&rows);
                    assert!(text.contains("1,234.5 ms"), "{label} editor: {rows:#?}");
                    assert!(text.contains("5,000 ms"), "{label} editor: {rows:#?}");
                    let states = detail_scroll_states(&mut editor, width, height);
                    for phrase in consequences {
                        assert!(
                            states.iter().any(|state| state.contains(phrase)),
                            "{label} editor missing {phrase:?}: {states:#?}"
                        );
                    }
                    assert!(matches!(editor.mode, Mode::Edit(_)));
                }
            }
        });
    }
    let wide = flat(&draw(&editor, 90, 30));
    assert!(wide.contains("←→ detail"), "{wide}");
}

#[test]
fn narrow_editor_choice_values_are_never_truncated_when_visible() {
    let (mut editor, _) = opened();
    load(
        &mut editor,
        vec![view(ACCOUNT, 1234.5, SettingSource::User, 2)],
    );
    assert_eq!(editor.key(key(KeyCode::Enter)), Step::Stay);
    let choices: Vec<String> = match &editor.mode {
        Mode::Edit(edit) => edit
            .choices
            .iter()
            .map(|choice| choice.label.clone())
            .collect(),
        Mode::Browse | Mode::Models(_) => panic!("expected editor"),
    };
    for width in [44, 40, 30, 24] {
        for height in [20, 16, 12] {
            for (index, expected) in choices.iter().enumerate() {
                if let Mode::Edit(edit) = &mut editor.mode {
                    edit.selected = index;
                }
                let rows = draw(&editor, width, height);
                let text = flat(&rows);
                assert!(
                    text.contains(expected.as_str()),
                    "{width}x{height} choice {index} {expected:?}: {rows:#?}"
                );
                if expected == "Default" {
                    assert!(
                        text.contains("5,000 ms"),
                        "{width}x{height} default value: {rows:#?}"
                    );
                }
            }
        }
    }
}

fn detail_scroll_states(ui: &mut SettingsUi, width: u16, height: u16) -> Vec<String> {
    for _ in 0..64 {
        ui.key(key(KeyCode::Left));
    }
    let mut states = Vec::new();
    for _ in 0..64 {
        let text = flat(&draw(ui, width, height));
        if states.last() == Some(&text) {
            break;
        }
        states.push(text);
        assert_eq!(ui.key(key(KeyCode::Right)), Step::Stay);
    }
    states
}

impl SettingsUi {
    fn edit_selected(&self) -> usize {
        match &self.mode {
            Mode::Edit(edit) => edit.selected,
            Mode::Browse | Mode::Models(_) => panic!("expected editor"),
        }
    }
}

#[test]
fn browser_viewport_keeps_selected_setting_visible_with_more_settings_than_fit() {
    // The pure viewport uses the same BrowserBlock list as the real
    // renderer; 20 settings means many more rows than fit in one screen.
    let build = |selected: usize| -> Vec<BrowserBlock> {
        (0..20)
            .map(|index| BrowserBlock {
                row: None,
                selected: index == selected,
                lines: vec![
                    Line::raw(format!("setting {index}")),
                    Line::raw(format!("provider-value {index}")),
                ],
            })
            .collect()
    };
    for selected in [0, 1, 5, 10, 18, 19] {
        for capacity in [3, 7, 12] {
            let blocks = build(selected);
            let lines = SettingsUi::browser_viewport(&blocks, capacity);
            assert_eq!(
                lines.len(),
                capacity,
                "selected {selected} capacity {capacity}"
            );
            let text: String = lines
                .iter()
                .flat_map(|line| line.spans.iter())
                .map(|span| span.content.as_ref())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains(&format!("setting {selected}")),
                "selected {selected} missing for capacity {capacity}: {text}"
            );
            assert!(
                text.contains(&format!("provider-value {selected}")),
                "selected detail missing for selected {selected} capacity {capacity}: {text}"
            );
        }
    }

    // Two real settings exceed a short browser viewport: whichever row is
    // selected must remain visible (including its value/provider line).
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![
            view(API, 5000.0, SettingSource::Default, 0),
            view(ACCOUNT, 1234.5, SettingSource::User, 2),
        ],
    );
    for (id, value, provider) in [
        (API, "5,000 ms", "API key"),
        (ACCOUNT, "1,234.5 ms", "Account"),
    ] {
        ui.selected = Some(Row::Setting(id));
        for (width, height) in [(44, 8), (24, 8)] {
            let rows = draw(&ui, width, height);
            let text = flat(&rows);
            assert!(text.contains(value), "{width}x{height} {id:?}: {rows:#?}");
            assert!(
                text.contains(provider),
                "{width}x{height} {id:?}: {rows:#?}"
            );
        }
    }
}

#[test]
fn narrow_terminals_preserve_provider_labels() {
    let (mut ui, _) = opened();
    load(
        &mut ui,
        vec![
            view(API, 5000.0, SettingSource::Default, 0),
            view(ACCOUNT, 1234.5, SettingSource::User, 2),
        ],
    );
    for (id, value, provider) in [
        (API, "5,000 ms", "API key"),
        (ACCOUNT, "1,234.5 ms", "Account"),
    ] {
        ui.selected = Some(Row::Setting(id));
        for width in [44, 40, 30, 24, 16] {
            for height in [20, 16, 12] {
                let text = flat(&draw(&ui, width, height));
                assert!(
                    text.contains(provider),
                    "browser {width}x{height} missing {provider}: {text}"
                );
                if width >= 24 {
                    assert!(
                        text.contains(value),
                        "browser {width}x{height} missing {value}: {text}"
                    );
                }
            }
        }
    }
    // Editor header keeps the distinguishing provider label as well.
    for (id, provider) in [(API, "API key"), (ACCOUNT, "Account")] {
        let (mut editor, _) = opened();
        load(
            &mut editor,
            vec![view(id, 5000.0, SettingSource::Default, 0)],
        );
        assert_eq!(editor.key(key(KeyCode::Enter)), Step::Stay);
        for width in [44, 30, 24, 16] {
            let text = flat(&draw(&editor, width, 20));
            assert!(
                text.contains(provider),
                "editor {width} missing {provider}: {text}"
            );
        }
    }
}

#[test]
fn detail_scroll_hint_remains_visible_when_description_overflows() {
    let (mut browser, _) = opened();
    load(
        &mut browser,
        vec![
            view(API, 5000.0, SettingSource::Default, 0),
            view(ACCOUNT, 1234.5, SettingSource::User, 2),
        ],
    );
    for width in [44, 40, 30, 24] {
        let rows = draw(&browser, width, 12);
        assert!(
            browser.detail_max.get() > 0,
            "{width}: detail should overflow"
        );
        let text = flat(&rows);
        assert!(
            text.contains("←→ detail"),
            "{width}x12 browser hint: {text}"
        );
    }
    assert_eq!(browser.key(key(KeyCode::Enter)), Step::Stay);
    for width in [44, 40, 30, 24] {
        let rows = draw(&browser, width, 12);
        assert!(
            browser.detail_max.get() > 0,
            "{width}: editor detail should overflow"
        );
        let text = flat(&rows);
        assert!(text.contains("←→ detail"), "{width}x12 editor hint: {text}");
    }
}

#[test]
fn unknown_source_is_not_mislabeled_default() {
    let (mut ui, _) = opened();
    let mut item = view(ACCOUNT, 5000.0, SettingSource::Unknown, 0);
    item.base_source = BaseSource::Unknown;
    load(&mut ui, vec![item]);
    let text = flat(&draw(&ui, 90, 30));
    assert!(text.contains("Unknown"), "{text}");
    assert!(!text.contains("Default"), "{text}");
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    let text = flat(&draw(&ui, 90, 30));
    assert!(text.contains("Current: 5,000 ms · Unknown"), "{text}");
    assert!(text.contains("Unknown"), "{text}");
    assert!(text.contains("5,000 ms · source unknown"), "{text}");
    assert!(!text.contains("Harness default"), "{text}");
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    assert!(matches!(ui.mode, Mode::Browse));
    assert!(
        ui.notice.as_ref().is_some_and(|(message, _)| {
            message.contains("Configuration source is unavailable")
        })
    );
    assert!(ui.pending.is_none());
}

#[test]
fn narrow_terminals_and_all_themes_render_without_panicking() {
    let (mut browser, _) = opened();
    load(
        &mut browser,
        vec![
            view(
                SettingId::DeepSeekApiKeyModelTimeout,
                5000.0,
                SettingSource::Default,
                0,
            ),
            view(
                SettingId::DeepSeekAccountModelTimeout,
                1234.5,
                SettingSource::User,
                2,
            ),
        ],
    );
    let (mut editor, _) = opened();
    load(
        &mut editor,
        vec![view(
            SettingId::DeepSeekAccountModelTimeout,
            1234.5,
            SettingSource::User,
            2,
        )],
    );
    assert_eq!(editor.key(key(KeyCode::Enter)), Step::Stay);
    for palette in ["plain", "tide", "ember", "paper", "contrast"] {
        crate::theme::with_test_palette(palette, || {
            for (width, height) in [(90, 30), (44, 20), (40, 16), (30, 12), (16, 8)] {
                let rows = draw(&browser, width, height);
                assert_eq!(
                    rows.len(),
                    usize::from(height),
                    "{palette} {width}x{height}"
                );
                let rows = draw(&editor, width, height);
                assert_eq!(
                    rows.len(),
                    usize::from(height),
                    "{palette} {width}x{height}"
                );
            }
        });
    }
    let text = flat(&draw(&editor, 44, 20));
    assert!(text.contains("DeepSeek · Account"), "{text}");
    assert!(text.contains("1,234.5 ms"), "{text}");
    assert!(text.contains("Current:"), "{text}");
    assert!(text.contains("Default"), "{text}");
    assert!(text.contains("Fast fallback"), "{text}");
    assert!(text.contains("Enter") || text.contains("enter"), "{text}");
}

#[test]
fn wrapped_settings_text_sanitizes_raw_protocol_reasons() {
    fn assert_clean(rows: &[String], label: &str) -> String {
        let text = rows.join("\n");
        for row in rows {
            for ch in row.chars() {
                assert!(
                    !crate::display::is_terminal_control(ch),
                    "{label}: unsafe U+{:04X} reached the frame: {text:#?}",
                    ch as u32
                );
            }
        }
        text
    }

    let raw = "bad\u{1b}\u{202e}\u{2028}\u{2029}\x07\n\r\t next";
    let (mut ui, request) = opened();
    assert_eq!(
        ui.apply(
            request,
            Ok(SettingsReply::Snapshot(SettingsSnapshot {
                subagents: None,
                capable: false,
                reason: Some(format!("unavailable {raw}")),
                settings: Vec::new(),
            })),
        ),
        Step::Stay
    );
    let rows = draw(&ui, 90, 30);
    let text = assert_clean(&rows, "unavailable");
    assert!(text.contains("unavailable"), "{text:#?}");
    assert!(text.contains('\u{fffd}'), "{text:#?}");

    let (mut ui, _) = opened();
    let mut entry = view(
        SettingId::DeepSeekApiKeyModelTimeout,
        5_000.0,
        SettingSource::External,
        0,
    );
    entry.reason = Some(format!("Overridden {raw}"));
    load(&mut ui, vec![entry]);
    let rows = draw(&ui, 90, 30);
    let text = assert_clean(&rows, "external reason");
    assert!(text.contains("Read-only:"), "{text:#?}");
    assert!(text.contains("Overridden"), "{text:#?}");
    assert!(text.contains('\u{fffd}'), "{text:#?}");
}

fn limit_editor(value: f64, source: SettingSource) -> SettingsUi {
    let (mut ui, _) = opened();
    let limit = SettingView {
        base_value: 8.0,
        ..view(SettingId::ActiveSubagents, value, source, 4)
    };
    let timeout = view(
        SettingId::DeepSeekApiKeyModelTimeout,
        5000.0,
        SettingSource::Default,
        0,
    );
    load(&mut ui, vec![timeout, limit]);
    ui
}

#[test]
fn the_subagent_limit_leads_the_browser_under_its_own_heading() {
    let ui = limit_editor(8.0, SettingSource::Default);
    let rows = draw(&ui, 100, 30);
    let at = |text: &str| rows.iter().position(|row| row.contains(text)).unwrap();
    assert!(at("Subagents") < at("Active at once"), "{rows:#?}");
    assert!(at("Active at once") < at("Providers"), "{rows:#?}");
    assert!(rows[at("Active at once")].contains('8'));
    assert_eq!(ui.selected, Some(Row::Setting(SettingId::ActiveSubagents)));

    // Its source shows only when it is not Harness's own number.
    let row = |source| {
        let rows = draw(&limit_editor(16.0, source), 100, 30);
        rows.into_iter()
            .find(|row| row.contains("Active at once"))
            .unwrap()
    };
    assert!(row(SettingSource::User).contains("16 · Custom"));
    assert!(row(SettingSource::External).contains("16 · External"));
}

#[test]
fn a_typed_number_is_listed_chosen_and_sent() {
    let mut ui = limit_editor(8.0, SettingSource::Default);
    assert_eq!(ui.key(key(KeyCode::Enter)), Step::Stay);
    typed(&mut ui, "0x24");
    let text = flat(&draw(&ui, 100, 30));
    assert!(text.contains("24 at once Your number"), "{text}");
    assert!(text.contains("type a number"), "{text}");
    assert!(!text.contains("rate limits, and costs"), "{text}");
    let step = ui.key(key(KeyCode::Enter));
    let (_, action) = send_step(step);
    assert_eq!(action, SettingsAction::Set(24.0));
    // The save under way is not changed by more typing.
    typed(&mut ui, "9");
    assert!(flat(&draw(&ui, 100, 30)).contains("24 at once"));
}

#[test]
fn typing_a_listed_number_highlights_it_and_backspace_goes_back() {
    let mut ui = limit_editor(16.0, SettingSource::User);
    ui.key(key(KeyCode::Enter));
    let selected = |ui: &SettingsUi| match &ui.mode {
        Mode::Edit(edit) => (edit.choices.len(), edit.choices[edit.selected].value),
        _ => panic!("editor closed"),
    };
    assert_eq!(selected(&ui), (5, 16.0));
    typed(&mut ui, "32");
    assert_eq!(selected(&ui), (5, 32.0));
    ui.key(key(KeyCode::Backspace));
    assert_eq!(selected(&ui), (6, 3.0));
    ui.key(key(KeyCode::Backspace));
    ui.key(key(KeyCode::Backspace));
    assert_eq!(selected(&ui), (5, 16.0));
    // Harness's own number resets the override instead of storing it.
    typed(&mut ui, "8");
    let (_, action) = send_step(ui.key(key(KeyCode::Enter)));
    assert_eq!(action, SettingsAction::Reset);
}

#[test]
fn many_subagents_warn_before_enter_without_resizing_the_dialog() {
    let mut ui = limit_editor(8.0, SettingSource::Default);
    ui.key(key(KeyCode::Enter));
    let height = |rows: &[String]| rows.iter().filter(|row| row.contains('│')).count();
    let before = draw(&ui, 100, 30);
    ui.key(key(KeyCode::PageDown));
    let after = draw(&ui, 100, 30);
    assert!(flat(&after).contains("That is a lot at once"), "{after:#?}");
    assert_eq!(height(&before), height(&after), "{after:#?}");

    ui.paste("999\n");
    let text = flat(&draw(&ui, 100, 30));
    assert!(text.contains("999 at once Your number"), "{text}");
    assert!(text.contains("That is a lot at once"), "{text}");
    typed(&mut ui, "9");
    assert!(!flat(&draw(&ui, 100, 30)).contains("9999"));
    for (width, height) in [(1, 1), (20, 6), (40, 10), (80, 24)] {
        draw(&ui, width, height);
    }
}

#[test]
fn a_timeout_takes_no_typed_number() {
    let mut ui = limit_editor(8.0, SettingSource::Default);
    ui.key(key(KeyCode::Down));
    ui.key(key(KeyCode::Enter));
    typed(&mut ui, "42");
    let text = flat(&draw(&ui, 100, 30));
    assert!(
        !text.contains("42 ms") && !text.contains("Your number"),
        "{text}"
    );
}
