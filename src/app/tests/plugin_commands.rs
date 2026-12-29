use super::*;

fn plugin_app() -> App {
    let mut app = shell_app();
    app.apply(Update::PluginCommands(vec![
        ("autotree".into(), "Worktrees\nmore".into()),
        ("model".into(), "never replaces dshrs's own".into()),
    ]));
    app
}

fn run(line: &str) -> Option<Effect> {
    Some(Effect::Control(Control::RunCommand { line: line.into() }))
}

fn labels(app: &App) -> Vec<String> {
    app.suggestions().into_iter().map(|row| row.label).collect()
}

#[test]
fn a_plugin_command_is_offered_and_run_without_a_prompt() {
    let mut app = plugin_app();
    app.apply(Update::SkillMatches(Ok(vec![(
        "autotree".into(),
        "a skill of the same name".into(),
    )])));
    type_text(&mut app, "/auto");
    assert_eq!(labels(&app), ["/autotree"]);
    assert_eq!(app.suggestions()[0].detail, "Worktrees");
    assert_eq!(press(&mut app, KeyCode::Enter), run("/autotree"));
    assert!(app.draft.is_empty() && app.plugin_command_running());

    app.apply(Update::Accepted);
    app.apply(Update::CommandDone {
        text: "On here".into(),
        error: false,
    });
    assert!(!app.plugin_command_running() && !app.busy());
    let shown = texts(&app).join("\n");
    assert!(shown.contains("/autotree") && shown.contains("On here"));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "/autotree");
}

#[test]
fn a_plugin_command_runs_during_a_turn_instead_of_steering() {
    let mut app = plugin_app();
    app.apply(Update::Running(true));
    assert!(app.steering());
    type_text(&mut app, " /Autotree   off ");
    assert_eq!(press(&mut app, KeyCode::Enter), run("/autotree   off "));
    for ctrl_c in [false, true] {
        app.apply(Update::Running(true));
        assert_eq!(stop_key(&mut app, ctrl_c), Some(Effect::Interrupt));
        app.apply(Update::Running(false));
        let stop = Some(Effect::Control(Control::StopCommand));
        assert_eq!(stop_key(&mut app, ctrl_c), stop);
        assert!(app.plugin_command_stopping());
        // Its plugin may take it off the list while it runs.
        app.apply(Update::PluginCommands(Vec::new()));
        assert!(app.plugin_command_stopping());
        // One that could not be stopped can be asked again.
        app.apply(Update::CommandNotStopped("no answer".into()));
        assert!(app.plugin_command_running() && !app.plugin_command_stopping());
    }
    app.apply(Update::Rejected("no session".into()));
    assert_eq!(app.draft.text(), " /Autotree   off", "the draft is back");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("refused the command")
    );
}

#[test]
fn only_what_is_on_screen_and_offered_now_is_a_command() {
    let mut app = plugin_app();
    app.draft.paste("/autotree on\nand more");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(!app.draft.is_empty() && !app.admitting);

    app.draft.set("/autotree o\u{200b}ff");
    assert_eq!(press(&mut app, KeyCode::Enter), None);

    app.draft.clear();
    app.stage(staged_image("one.png"));
    type_text(&mut app, "/autotree on");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    app.clear_staged();

    // Without the bridge Harness gets it as a prompt, as before.
    app.apply(Update::Bridge(false));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/autotree on".into()))
    );
}

#[test]
fn a_plugin_command_is_not_sent_to_the_subagent_on_screen() {
    let mut app = agents::viewing(1, 0);
    app.apply(Update::PluginCommands(vec![(
        "autotree".into(),
        String::new(),
    )]));
    type_text(&mut app, "/autotree");
    assert!(app.on_page(|app| app.suggestions()).is_empty());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    let hint = app.toast.as_ref().unwrap().0.clone();
    assert!(
        hint.contains("/autotree applies to the main agent"),
        "{hint}"
    );
}

#[test]
fn a_name_the_subagent_view_refuses_does_not_complete_to_another() {
    let mut app = agents::viewing(1, 0);
    app.apply(Update::PluginCommands(vec![("qui".into(), String::new())]));
    type_text(&mut app, "/qui");
    assert!(app.on_page(|app| app.suggestions()).is_empty());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.toast.as_ref().unwrap().0.contains("/qui applies to"));
}

#[test]
fn a_launch_prompt_never_runs_as_a_command() {
    for (prompt, bridge_first) in ["/autotree off", "/compact"]
        .into_iter()
        .flat_map(|prompt| [(prompt, true), (prompt, false)])
    {
        let mut app = App::new(app().info.clone());
        app.set_launch(Launch {
            prompt: Some(prompt.into()),
            resume: LaunchResume::No,
        });
        let listed = Update::PluginCommands(vec![("autotree".into(), String::new())]);
        if bridge_first {
            app.apply(listed);
            app.apply(Update::Bridge(true));
            app.apply(Update::Ready);
        } else {
            app.apply(Update::Ready);
            app.apply(listed);
            app.apply(Update::Bridge(true));
        }
        assert!(!app.admitting, "{prompt}");
        assert_eq!(app.draft.text(), prompt);
        assert!(press(&mut app, KeyCode::Enter).is_some());
        assert!(app.admitting);
    }
}

#[test]
fn a_running_plugin_command_keeps_its_session() {
    let mut app = plugin_app();
    type_text(&mut app, "/autotree clean");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "/new");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.plugin_command_running());
}

#[test]
fn a_launch_prompt_that_only_looks_like_a_command_is_sent() {
    let mut app = App::new(app().info.clone());
    app.set_launch(Launch {
        prompt: Some("/tmp/x is full".into()),
        resume: LaunchResume::No,
    });
    app.apply(Update::Ready);
    assert!(!app.admitting);
    app.apply(Update::PluginCommands(Vec::new()));
    app.apply(Update::Bridge(true));
    assert!(app.admitting);
}

#[test]
fn a_reserved_name_does_not_complete_to_a_plugins() {
    let mut app = shell_app();
    app.apply(Update::PluginCommands(vec![(
        "export-all".into(),
        String::new(),
    )]));
    type_text(&mut app, "/export");
    assert!(!labels(&app).contains(&"/export-all".into()));
    assert_ne!(press(&mut app, KeyCode::Enter), run("/export-all"));
    app.draft.set("/export-");
    assert_eq!(labels(&app), ["/export-all"]);
}

#[test]
fn a_command_that_ends_leaves_a_newer_draft_alone() {
    for text in ["/autotree x", "/compact"] {
        let start = || {
            let mut app = plugin_app();
            app.draft.set(text);
            press(&mut app, KeyCode::Enter);
            assert!(app.draft.is_empty() && app.admitting, "{text}");
            app
        };
        let mut app = start();
        app.draft.set(text);
        app.apply(Update::Accepted);
        assert_eq!(app.draft.text(), text);

        let mut app = start();
        app.draft.set("something else");
        app.apply(Update::Rejected("stopped".into()));
        assert_eq!(app.draft.text(), "something else");
        let hint = app.toast.as_ref().unwrap().0.clone();
        assert!(hint.contains("command kept in prompt history"), "{hint}");
        assert_eq!(app.history.last().unwrap().text(), text);
        // Refused, so not kept for other sessions (ADR 0024).
        assert!(app.past.is_empty() && app.unsaved_prompts.is_empty());

        let mut app = start();
        app.draft.set("something else");
        app.apply(Update::SubmissionUncertain("no answer".into()));
        assert_eq!(app.draft.text(), "something else");
        let hint = app.toast.as_ref().unwrap().0.clone();
        assert!(hint.contains("command kept in prompt history"), "{hint}");
    }
}

#[test]
fn a_shortcut_after_a_plugin_command_is_not_one() {
    let mut app = plugin_app();
    app.draft.set("/autotree x");
    press(&mut app, KeyCode::Enter);
    app.apply(Update::Accepted);
    app.begin_shortcut_submission("/plan".into());
    assert!(app.admitting && !app.plugin_command_running());
}

#[test]
fn an_argument_goes_to_harness_as_typed() {
    let app = plugin_app();
    let line = |text: &str| app.plugin_command(text).unwrap();
    assert_eq!(line("  /AUTOTREE a  b  "), "/autotree a  b  ");
    assert_eq!(line("/autotree\u{a0}off"), "/autotree off");
    assert_eq!(line("/autotree"), "/autotree");
}

#[test]
fn a_command_stopped_before_it_was_sent_is_no_error() {
    for draft in ["", "something else"] {
        let mut app = plugin_app();
        app.draft.set("/autotree x");
        press(&mut app, KeyCode::Enter);
        app.draft.set(draft);
        press(&mut app, KeyCode::Esc);
        assert!(app.plugin_command_stopping());
        app.apply(Update::CommandWithdrawn);
        assert!(!app.busy());
        let kept = if draft.is_empty() {
            "/autotree x"
        } else {
            draft
        };
        assert_eq!(app.draft.text(), kept);
        let (hint, tone, _) = app.toast.as_ref().unwrap();
        assert!(hint.starts_with("Stopped before it started"), "{hint}");
        assert_eq!(*tone, Tone::Info);
        assert_eq!(hint.contains("prompt history"), !draft.is_empty());
    }
}

#[test]
fn quitting_says_that_a_command_is_running() {
    let mut app = plugin_app();
    app.draft.set("/autotree x");
    press(&mut app, KeyCode::Enter);
    let quit = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(app.key(quit), None);
    let hint = app.toast.as_ref().unwrap().0.clone();
    assert!(hint.starts_with("A command is running"), "{hint}");
    assert_eq!(app.key(quit), Some(Effect::Quit));
}

#[test]
fn a_launch_prompt_does_not_wait_for_a_bridge_that_never_comes() {
    let never = [
        [Update::NoBridge, Update::Ready],
        [Update::Ready, Update::NoBridge],
        [Update::Ready, Update::Bridge(false)],
    ];
    for updates in never {
        let mut apps = [("/tmp/x is full", true), ("/compact", false)].map(|(prompt, sent)| {
            let mut app = App::new(app().info.clone());
            app.set_launch(Launch {
                prompt: Some(prompt.into()),
                resume: LaunchResume::No,
            });
            (app, sent)
        });
        for update in updates {
            for (app, _) in &mut apps {
                app.apply(match &update {
                    Update::Ready => Update::Ready,
                    Update::Bridge(connected) => Update::Bridge(*connected),
                    _ => Update::NoBridge,
                });
            }
        }
        for (app, sent) in apps {
            assert_eq!(app.admitting, sent);
            assert!(app.launch.is_none());
        }
    }
}

#[test]
fn a_command_that_history_takes_over_says_so_and_ends_browsing() {
    for update in [
        Update::AdmissionUncertain("no answer".into()),
        Update::Disconnected("gone".into()),
        Update::Rejected("no".into()),
    ] {
        let mut app = plugin_app();
        app.remember_input(Prompt::from("earlier"));
        app.draft.set("/autotree x");
        press(&mut app, KeyCode::Enter);
        app.draft.set("mine");
        press(&mut app, KeyCode::Up);
        assert_eq!(app.draft.text(), "earlier");
        app.apply(update);
        let hint = app.toast.as_ref().unwrap().0.to_lowercase();
        assert!(hint.contains("command kept in prompt history"), "{hint}");
        assert!(app.browsing.is_none());
        assert_eq!(app.draft.text(), "earlier");
        let kept: Vec<_> = app.history.iter().map(Prompt::text).collect();
        assert_eq!(kept, ["earlier", "mine", "/autotree x"]);
    }
}
