use super::{agents::viewing, *};

/// The bridge is there and Harness has listed the skills.
fn listed(app: &mut App) {
    app.apply(Update::PluginCommands(vec![(
        "autotree".into(),
        "Worktrees".into(),
    )]));
    app.apply(Update::SkillMatches(Ok(vec![(
        "release-notes".into(),
        "Write them".into(),
    )])));
    app.take_effects();
}

fn listed_app() -> App {
    let mut app = shell_app();
    listed(&mut app);
    app
}

fn enter(app: &mut App, text: &str) -> Option<Effect> {
    app.draft.set(text);
    press(app, KeyCode::Enter)
}

fn hint(app: &App) -> &str {
    app.toast.as_ref().map_or("", |toast| &toast.0)
}

#[test]
fn a_mistyped_command_is_sent_only_by_a_second_enter() {
    let mut app = listed_app();
    for (typed, near) in [
        ("/modle", "/model"),
        ("/Modle x", "/model"),
        (" /autotre off", "/autotree"),
        ("/release-note", "/release-notes"),
        ("/Release-notes", "/release-notes"),
        ("/auto off", "/autotree"),
    ] {
        app.draft.set(typed);
        assert_eq!(app.submit(), None, "{typed}");
        assert_eq!(app.draft.text(), typed);
        assert!(!app.admitting);
        assert!(
            hint(&app).contains(&format!("did you mean {near}?")),
            "{}",
            hint(&app)
        );
    }
    assert_eq!(enter(&mut app, "/tmp is full"), None);
    assert!(!hint(&app).contains("did you mean"), "{}", hint(&app));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/tmp is full".into()))
    );
    assert_eq!(hint(&app), "", "the question is answered");
}

#[test]
fn an_edit_or_the_same_typo_later_is_asked_about_again() {
    let mut app = listed_app();
    type_text(&mut app, "/modle");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    type_text(&mut app, "x");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    app.draft.clear();
    type_text(&mut app, "/modle");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit(_))
    ));
}

#[test]
fn what_is_not_an_unknown_command_is_sent_at_once() {
    for text in [
        "/tmp/x is full",
        "/release-notes for 1.2",
        "/5 of them",
        "/ hello",
        "/what? no",
        "see /modle",
        "/compact",
    ] {
        let mut app = listed_app();
        assert_eq!(enter(&mut app, text), Some(Effect::Submit(text.into())));
    }
    let mut app = listed_app();
    assert!(app.draft.paste_collapsed("/modle\n1\n2\n3\n4"));
    assert!(matches!(app.submit(), Some(Effect::Submit(_))));
    let mut app = listed_app();
    app.draft.set("/revew ");
    assert!(app.draft.paste_collapsed("1\n2\n3\n4\n5"));
    assert_eq!(app.submit(), None, "the name itself was typed");
}

#[test]
fn nothing_is_asked_without_harness_lists() {
    let unlisted: [fn(&mut App); 4] = [
        |app| app.apply(Update::Bridge(false)),
        |app| app.apply(Update::SkillMatches(Err("no".into()))),
        |app| app.skills.reading = true,
        |app| app.cwd_changed("/elsewhere"),
    ];
    for change in unlisted {
        let mut app = listed_app();
        change(&mut app);
        app.draft.set("/modle");
        assert_eq!(app.submit(), Some(Effect::Submit("/modle".into())));
    }
}

#[test]
fn a_running_turn_is_not_steered_by_a_typo() {
    let mut app = listed_app();
    app.apply(Update::Running(true));
    assert!(app.steering());
    assert_eq!(enter(&mut app, "/modle"), None);
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Steer { .. }))
    ));
}

#[test]
fn a_subagent_is_not_sent_a_typo_either() {
    let mut app = viewing(1, 1);
    listed(&mut app);
    type_text(&mut app, "/modle");
    app.apply(Update::SkillMatches(Ok(Vec::new())));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.shown_draft().text(), "/modle");
    assert!(hint(&app).contains("/model"), "{}", hint(&app));
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Work(_)))
    ));
}

#[test]
fn a_launch_prompt_is_sent_without_the_question() {
    let mut app = App::new(app().info.clone());
    app.set_launch(Launch {
        prompt: Some("/modle hello".into()),
        resume: LaunchResume::No,
    });
    listed(&mut app);
    app.apply(Update::Ready);
    app.apply(Update::Bridge(true));
    assert!(app.admitting);
}
