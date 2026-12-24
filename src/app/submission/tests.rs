use super::*;
use crate::{
    transcript::Info,
    transport::{FileMatch, Update},
};
use crossterm::event::{KeyCode, KeyModifiers};

fn app() -> App {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    app.apply(Update::Ready);
    app.cache_meter = false;
    app.skills.read_live = Some(true);
    app.composer_width = 74;
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<Effect> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn control(app: &mut App, ch: char) -> Option<Effect> {
    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL))
}

fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch));
    }
}

fn send(app: &mut App) -> String {
    let Some(Effect::Submit(text)) = press(app, KeyCode::Enter) else {
        panic!("Enter did not send");
    };
    app.apply(Update::Accepted);
    text
}

fn say(app: &mut App, text: &str) {
    type_text(app, text);
    send(app);
}

fn rows(app: &App) -> Vec<String> {
    app.draft.layout(app.composer_width).rows
}

fn replayed(prompts: &[&str]) -> App {
    let mut app = app();
    app.apply(Update::HistoryStart);
    for prompt in prompts {
        app.apply(Update::HistoricalInput((*prompt).into()));
    }
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: None,
    });
    app
}

/// "fix [block] now", with a block that ends inside a line.
fn mixed_draft(app: &mut App) {
    type_text(app, "fix ");
    assert!(app.draft.paste_collapsed("a\n\tb\r\nc\nd"));
    type_text(app, " now");
}

const MIXED: &str = "fix a\n\tb\r\nc\nd now";
const MIXED_ROW: &str = "fix [Pasted text 1: 4 lines] now";

#[test]
fn a_draft_replaced_by_a_search_result_comes_back() {
    for back in ["undo", "down"] {
        let mut app = app();
        say(&mut app, "old");
        mixed_draft(&mut app);
        control(&mut app, 'r');
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.draft.text(), "old");
        match back {
            "undo" => control(&mut app, '_'),
            _ => press(&mut app, KeyCode::Down),
        };
        assert_eq!(rows(&app), [MIXED_ROW], "{back}");
        assert_eq!(app.draft.text(), MIXED);
        // Its own undo steps came back with it.
        control(&mut app, '_');
        assert_eq!(app.draft.text(), MIXED.trim_end_matches("now"));
    }
}

#[test]
fn undo_takes_back_edits_before_the_recall() {
    let mut app = app();
    say(&mut app, "old");
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "er");
    control(&mut app, '_');
    assert_eq!(app.draft.text(), "old");
    control(&mut app, '_');
    assert_eq!(app.draft.text(), "draft");
    assert!(app.browsing.is_none());
}

#[test]
fn edits_to_recalled_prompts_survive_stepping_away() {
    let mut app = app();
    for prompt in ["one", "two"] {
        say(&mut app, prompt);
    }
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::Up);
    type_text(&mut app, " edited");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "one");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.draft.text(), "two edited");
    // Also past the draft, and without editing it again.
    press(&mut app, KeyCode::Down);
    assert_eq!(app.draft.text(), "draft");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "two edited");
    assert_eq!(app.history, ["one", "two"], "history keeps what was sent");

    assert_eq!(send(&mut app), "two edited");
    assert_eq!(app.history, ["one", "two", "draft", "two edited"]);
    for expected in ["two edited", "draft", "two"] {
        press(&mut app, KeyCode::Up);
        assert_eq!(app.draft.text(), expected);
    }
}

#[test]
fn dropped_entries_do_not_shift_the_one_on_screen() {
    let mut app = app();
    for index in 0..HISTORY {
        app.remember_input(Prompt::unknown(format!("prompt {index}")));
    }
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    app.remember_input(Prompt::unknown("late".into()));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), format!("prompt {}", HISTORY - 3));
    // The oldest entry goes while it is on screen.
    for _ in 0..HISTORY {
        press(&mut app, KeyCode::Up);
    }
    assert_eq!(app.draft.text(), "prompt 1");
    app.remember_input(Prompt::unknown("later".into()));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "prompt 1", "nothing older is left");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.draft.text(), "prompt 2");
}

#[test]
fn edits_go_with_the_entry_they_belong_to() {
    for on_screen in [false, true] {
        let mut app = app();
        for index in 0..HISTORY {
            app.remember_input(Prompt::unknown(format!("prompt {index}")));
        }
        app.show_history(0, true);
        type_text(&mut app, " edited");
        if !on_screen {
            press(&mut app, KeyCode::Down);
            assert_eq!(app.history_edits.len(), 1);
        }
        app.remember_input(Prompt::unknown("late".into()));
        press(&mut app, KeyCode::Down);
        assert!(app.history_edits.is_empty(), "on_screen={on_screen}");
    }
}

#[test]
fn history_is_bounded_by_text_as_well_as_by_count() {
    let mut app = app();
    for ch in ['a', 'b', 'c'] {
        let text = ch.to_string().repeat(LIMIT / 2);
        app.remember_input(Prompt::unknown(text));
    }
    assert_eq!(app.history.len(), 2);
    assert!(app.history[0].text().starts_with('b'));
    app.remember_input(Prompt::unknown("x".repeat(LIMIT + 1)));
    assert_eq!(app.history.len(), 2, "the composer could not hold it");
}

#[test]
fn arrows_step_past_commands_and_mentions_until_an_edit() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.files.files = vec![FileMatch {
        path: "src/main.rs".into(),
        directory: false,
    }];
    for prompt in ["oldest", "see @src", "/plan", "newest"] {
        app.remember_input(Prompt::new(prompt.into(), Shape::default()));
    }
    app.take_effects();
    for expected in ["newest", "/plan", "see @src", "oldest"] {
        press(&mut app, KeyCode::Up);
        assert_eq!(app.draft.text(), expected);
        assert!(app.suggestions().is_empty(), "{expected}");
    }
    for expected in ["see @src", "/plan", "newest"] {
        press(&mut app, KeyCode::Down);
        assert_eq!(app.draft.text(), expected);
    }
    assert_eq!(app.take_effects(), [], "browsing asks Harness for nothing");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.draft.text(), "/pla");
    assert_eq!(app.suggestions()[0].label, "/plan");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.draft.text(), "/plan");
}

#[test]
fn undoing_every_edit_shows_the_history_entry_again() {
    let mut app = app();
    for prompt in ["oldest", "/plan", "newest"] {
        app.remember_input(Prompt::new(prompt.into(), Shape::default()));
    }
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "x");
    control(&mut app, '_');
    assert_eq!(app.draft.text(), "/plan");
    assert!(app.suggestions().is_empty());
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "oldest");
    // The same text typed again is still an edit.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "n");
    assert!(!app.suggestions().is_empty());
}

#[test]
fn a_prompt_comes_back_as_it_looked() {
    // Sent, and cleared.
    for clear in [false, true] {
        let mut app = app();
        mixed_draft(&mut app);
        if clear {
            control(&mut app, 'c');
        } else {
            assert_eq!(send(&mut app), MIXED);
        }
        press(&mut app, KeyCode::Up);
        assert_eq!(rows(&app), [MIXED_ROW], "clear={clear}");
        assert_eq!(send(&mut app), MIXED, "every byte is sent again");
    }
    // A short inline paste stays readable.
    let mut app = app();
    type_text(&mut app, "look at ");
    app.paste("https://x.io/a");
    type_text(&mut app, " please  ");
    let sent = send(&mut app);
    press(&mut app, KeyCode::Up);
    assert_eq!(rows(&app), ["look at https://x.io/a please  "]);
    assert!(app.draft.collapsed_pastes().is_empty());
    assert_eq!(send(&mut app), sent);
}

#[test]
fn a_refused_steer_and_a_recalled_queue_keep_their_blocks() {
    let mut app = app();
    mixed_draft(&mut app);
    let mut report = DraftRecoveryReport::default();
    report.fallbacks.push(Prompt::of(&app.draft));
    app.draft.clear();
    assert!(app.stash_steer_recovery(report));
    press(&mut app, KeyCode::Up);
    assert_eq!(rows(&app), [MIXED_ROW]);
    press(&mut app, KeyCode::Down);

    type_text(&mut app, "newer");
    app.queue_recalled(Ok(QueueRecall {
        texts: vec![MIXED.into(), "from elsewhere".into()],
        ..QueueRecall::default()
    }));
    let blocks = app.draft.collapsed_pastes();
    assert_eq!((blocks.len(), &blocks[0]), (1, &(4..MIXED.len() - 4)));
    assert_eq!(rows(&app)[1..], ["from elsewhere", "newer"]);
    assert_eq!(app.draft.text(), format!("{MIXED}\nfrom elsewhere\nnewer"));
}

#[test]
fn prompts_of_a_resumed_session_are_shown_when_short_and_drawable() {
    let long = "x".repeat(801);
    let command = format!("/goal {}", "x".repeat(900));
    for (prompt, blocks) in [
        ("a plain typed prompt", 0),
        ("three\nshort\nlines", 0),
        (command.as_str(), 0),
        ("one\ntwo\nthree\nfour", 1),
        (long.as_str(), 1),
        ("bell \u{7}", 1),
        ("bidi \u{202e}txt", 1),
        ("/plan\r", 1),
    ] {
        let mut app = replayed(&[prompt]);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.draft.text(), prompt);
        assert_eq!(app.draft.collapsed_pastes().len(), blocks, "{prompt:?}");
        if blocks == 0 && !prompt.starts_with('/') {
            assert_eq!(send(&mut app), prompt);
        }
    }
}

#[test]
fn a_recalled_block_never_becomes_a_command() {
    for prompt in [
        Prompt::unknown("/plan\n\n\n\n".into()),
        Prompt::unknown("/plan \u{1b}".into()),
        {
            let mut draft = Composer::default();
            assert!(draft.paste_collapsed("/plan"));
            Prompt::of(&draft)
        },
    ] {
        let mut app = app();
        app.remember_input(prompt);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.draft.collapsed_pastes().len(), 1);
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(!app.draft.is_empty(), "refused, not run");
    }
}

#[test]
fn history_enters_a_long_prompt_at_the_near_end() {
    let mut app = app();
    app.composer_width = 10;
    app.remember_input(Prompt::new("first".into(), Shape::default()));
    for text in ["one\ntwo\nthree", "the quick brown fox", "unbreakableword"] {
        app.remember_input(Prompt::new(text.into(), Shape::default()));
    }
    let cursor = |app: &App| app.draft.layout(app.composer_width).cursor;
    press(&mut app, KeyCode::Up);
    assert_eq!(cursor(&app), (1, 5));
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "the quick brown fox");
    assert_eq!(cursor(&app).0, rows(&app).len() - 1);
    for _ in 0..rows(&app).len() {
        press(&mut app, KeyCode::Up);
    }
    assert_eq!(
        (app.draft.text(), cursor(&app)),
        ("one\ntwo\nthree", (2, 5))
    );
    for _ in 0..3 {
        press(&mut app, KeyCode::Up);
    }
    assert_eq!(app.draft.text(), "first");
    // Downwards every entry starts on its first row.
    press(&mut app, KeyCode::Down);
    assert_eq!(
        (app.draft.text(), cursor(&app)),
        ("one\ntwo\nthree", (0, 3))
    );
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.draft.text(), "the quick brown fox");
    assert_eq!(cursor(&app).0, 0);
    for _ in 0..rows(&app).len() {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.draft.text(), "unbreakableword");
    assert_eq!(cursor(&app), (0, 9), "before the split, not after it");
}

#[test]
fn search_finds_text_inside_blocks_and_tab_accepts() {
    let mut app = app();
    type_text(&mut app, "see ");
    assert!(app.draft.paste_collapsed("x\nneedle\ny\nz"));
    send(&mut app);
    say(&mut app, "newer");
    control(&mut app, 'r');
    type_text(&mut app, "needle");
    press(&mut app, KeyCode::Tab);
    assert!(app.modal.is_none());
    assert_eq!(rows(&app), ["see [Pasted text 1: 4 lines]"]);
}

#[test]
fn a_draft_left_behind_is_kept_in_history() {
    let mut app = app();
    say(&mut app, "old");
    mixed_draft(&mut app);
    press(&mut app, KeyCode::Up);
    control(&mut app, 's');
    assert_eq!(app.history, ["old", MIXED]);
    press(&mut app, KeyCode::Up);
    assert_eq!(rows(&app), [MIXED_ROW]);
}

#[test]
fn redoing_an_edit_to_a_recalled_prompt_keeps_the_draft_behind_it() {
    let mut app = app();
    say(&mut app, "sent");
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::Up);
    type_text(&mut app, " again");
    app.undo();
    app.redo();
    assert_eq!(app.draft.text(), "sent again");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.draft.text(), "draft");
}

#[test]
fn recalling_the_entry_on_screen_keeps_its_edits() {
    let mut app = app();
    say(&mut app, "earlier");
    press(&mut app, KeyCode::Up);
    type_text(&mut app, " EDIT1");
    control(&mut app, 'r');
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.draft.text(), "earlier EDIT1");
    type_text(&mut app, " EDIT2");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.draft.text(), "");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "earlier EDIT1 EDIT2");
}

#[test]
fn a_prompt_accepted_while_history_is_open_does_not_come_back() {
    for accepted in [true, false] {
        let mut app = app();
        say(&mut app, "before");
        type_text(&mut app, "hello");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Effect::Submit("hello".into()))
        );
        press(&mut app, KeyCode::Up);
        assert_eq!(app.draft.text(), "before");
        if accepted {
            app.apply(Update::Accepted);
        } else {
            app.apply(Update::Rejected("no".into()));
        }
        assert_eq!(app.draft.text(), "before", "what is on screen stays");
        for _ in 0..3 {
            press(&mut app, KeyCode::Down);
        }
        assert_eq!(app.draft.text(), if accepted { "" } else { "hello" });
    }
}

#[test]
fn a_command_run_from_history_gives_the_draft_back() {
    let mut app = app();
    say(&mut app, "sent");
    mixed_draft(&mut app);
    press(&mut app, KeyCode::Up);
    control(&mut app, 'u');
    type_text(&mut app, "/status");
    press(&mut app, KeyCode::Enter);
    assert_eq!(rows(&app), [MIXED_ROW]);
}

#[test]
fn a_session_switch_from_history_parks_the_draft_with_its_session() {
    for command in ["/new", "/resume s2", "picker"] {
        for fails in [false, true] {
            let mut app = app();
            app.session_attached = true;
            say(&mut app, "sent");
            app.apply(Update::Running(false));
            type_text(&mut app, "important unsent");
            press(&mut app, KeyCode::Up);
            let effect = if command == "picker" {
                app.pick_session("s2".into(), None)
            } else {
                control(&mut app, 'u');
                type_text(&mut app, command);
                press(&mut app, KeyCode::Enter)
            };
            assert!(
                matches!(effect, Some(Effect::NewSession | Effect::Resume(_))),
                "{command}: {effect:?}"
            );
            assert_eq!(app.draft.text(), "", "{command}");
            if fails {
                app.reject_switch("no");
            } else {
                app.session_started("s2".into());
                assert_eq!(app.draft.text(), "", "{command}");
                app.apply(Update::Ready);
                app.pick_session("s1".into(), None);
            }
            assert_eq!(app.draft.text(), "important unsent", "{command} {fails}");
        }
    }
}

#[test]
fn switching_from_an_edited_entry_keeps_both_texts() {
    let mut app = app();
    app.session_attached = true;
    say(&mut app, "sent");
    app.apply(Update::Running(false));
    type_text(&mut app, "important unsent");
    press(&mut app, KeyCode::Up);
    type_text(&mut app, " and edited");
    app.pick_session("s2".into(), None);
    app.session_started("s2".into());
    app.apply(Update::Ready);
    app.pick_session("s1".into(), None);
    assert_eq!(app.draft.text(), "sent and edited");
    control(&mut app, 'u');
    control(&mut app, 's');
    assert_eq!(app.draft.text(), "important unsent");
}

#[test]
fn escape_on_the_slash_menu_keeps_an_edited_entry() {
    let mut app = app();
    say(&mut app, "sent");
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::Up);
    control(&mut app, 'u');
    type_text(&mut app, "/pl");
    assert!(!app.suggestions().is_empty());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.draft.text(), "draft");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "/pl");
    // Without history, undo brings the closed command back.
    let mut app = self::app();
    type_text(&mut app, "/pl");
    press(&mut app, KeyCode::Esc);
    assert!(app.draft.is_empty());
    control(&mut app, '_');
    assert_eq!(app.draft.text(), "/pl");
}

#[test]
fn picking_a_skill_after_browsing_history_keeps_the_draft() {
    let mut app = app();
    say(&mut app, "sent");
    app.apply(Update::Running(false));
    type_text(&mut app, "important unsent");
    press(&mut app, KeyCode::Up);
    control(&mut app, 'u');
    type_text(&mut app, "/skills");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.draft.text(), "important unsent");
    app.picked(crate::modal::PickerKind::Skills, "review".into());
    assert_eq!(app.draft.text(), "/review ");
    app.undo();
    app.undo();
    assert_eq!(app.draft.text(), "important unsent");
    app.redo();
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "important unsent", "also in history");
}

#[test]
fn a_new_session_still_says_that_the_draft_was_stashed() {
    let mut app = app();
    say(&mut app, "sent");
    type_text(&mut app, "important unsent");
    press(&mut app, KeyCode::Up);
    type_text(&mut app, " and edited");
    app.session_started("s2".into());
    assert!(app.toast.as_ref().unwrap().0.contains("stashed"));
}

#[test]
fn up_reaches_earlier_sessions_after_this_ones_prompts() {
    let mut app = app();
    app.set_past_prompts(vec!["older".into(), "/plan".into()]);
    say(&mut app, "now");
    app.apply(Update::Running(false));
    type_text(&mut app, "never sent");
    control(&mut app, 'c');
    let saved = app.take_unsaved_prompts();
    assert_eq!(
        saved,
        ["now"],
        "cleared drafts and old prompts are not saved"
    );
    for expected in ["never sent", "now", "/plan", "older"] {
        press(&mut app, KeyCode::Up);
        assert_eq!(app.draft.text(), expected);
    }
    app.session_started("s2".into());
    assert_eq!(app.history, ["older", "/plan", "now"]);
}

#[test]
fn a_resumed_sessions_prompts_come_first_and_only_once() {
    let mut app = app();
    let mut draft = Composer::default();
    draft.paste_collapsed("1\n2\n3\n4");
    app.set_past_prompts(vec![Prompt::of(&draft), "other session".into()]);
    app.apply(Update::HistoryStart);
    for text in ["1\n2\n3\n4", "mine"] {
        app.apply(Update::HistoricalInput(text.into()));
    }
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: None,
    });
    assert_eq!(app.history, ["other session", "1\n2\n3\n4", "mine"]);
    assert!(app.history[1].is_known(), "it keeps its block");
    assert!(app.take_unsaved_prompts().is_empty());
}

#[test]
fn history_keeps_the_commands_dshrs_runs() {
    let mut app = app();
    type_text(&mut app, "/enter queue");
    press(&mut app, KeyCode::Enter);
    // The menu completes a partial name; history gets the whole one.
    type_text(&mut app, "/stat");
    press(&mut app, KeyCode::Enter);
    // Refused: it stays in the prompt instead.
    type_text(&mut app, "/enter sideways");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.draft.text(), "/enter sideways");
    app.draft.clear();
    type_text(&mut app, "/quit");
    assert_eq!(press(&mut app, KeyCode::Enter), Some(Effect::Quit));
    assert_eq!(app.history, ["/enter queue", "/status"]);
    assert_eq!(app.take_unsaved_prompts(), ["/enter queue", "/status"]);
}

#[test]
fn refused_commands_stay_in_the_prompt_and_out_of_history() {
    let mut app = app();
    app.info.model = "unknown".into();
    for _ in 0..attachments::MAX_IMAGES {
        app.stage(Image {
            name: "a.png".into(),
            mime: "image/png",
            bytes: 1,
            data: Default::default(),
            file: None,
        });
    }
    for command in ["/image a.png", "/reasoning high"] {
        type_text(&mut app, command);
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.draft.text(), command);
        app.draft.clear();
    }
    assert!(app.history.is_empty());
    assert!(app.take_unsaved_prompts().is_empty());
}

#[test]
fn a_command_over_a_history_entry_is_kept_and_the_draft_returns() {
    let mut app = app();
    say(&mut app, "sent");
    app.apply(Update::Running(false));
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::Up);
    control(&mut app, 'u');
    type_text(&mut app, "/enter steer");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.draft.text(), "draft");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "/enter steer");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.draft.text(), "draft");
}

/// A turn is running and can be interrupted.
fn turn() -> App {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::TurnStarted);
    app
}

fn toast(app: &App) -> &str {
    &app.toast.as_ref().unwrap().0
}

#[test]
fn ctrl_c_steps_back_from_a_turn_to_the_draft_to_quitting() {
    let mut app = turn();
    type_text(&mut app, "draft");
    assert_eq!(control(&mut app, 'c'), Some(Effect::Interrupt));
    assert_eq!(app.draft.text(), "draft", "stopping keeps the draft");
    // The turn hangs: the next presses still lead out.
    assert_eq!(control(&mut app, 'c'), None);
    assert!(app.draft.is_empty());
    assert_eq!(control(&mut app, 'c'), None);
    assert_eq!(toast(&app), "Still stopping · press ctrl+c again to quit");
    assert_eq!(control(&mut app, 'c'), Some(Effect::Quit));
}

#[test]
fn a_turn_is_interrupted_once_until_it_ends_or_the_interrupt_fails() {
    let ends: [fn() -> Update; 5] = [
        || Update::TurnEnded { problem: None },
        || Update::TurnStarted,
        || Update::Settled { error: None },
        || Update::InterruptFailed("Interrupt not confirmed: timed out.".into()),
        || Update::Bridge(true),
    ];
    for (index, end) in ends.iter().enumerate() {
        let mut app = turn();
        assert_eq!(press(&mut app, KeyCode::Esc), Some(Effect::Interrupt));
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!(toast(&app), "Still stopping");
        app.apply(end());
        assert_eq!(app.stopping, index == 4, "{index}");
        app.apply(Update::Running(true));
        let again = (index != 4).then_some(Effect::Interrupt);
        assert_eq!(press(&mut app, KeyCode::Esc), again, "{index}");
    }
}

#[test]
fn an_unrelated_failure_does_not_allow_a_second_interrupt() {
    let mut app = turn();
    assert_eq!(press(&mut app, KeyCode::Esc), Some(Effect::Interrupt));
    app.apply(Update::Failed("Could not list skills: timed out.".into()));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(toast(&app), "Still stopping");
}

#[test]
fn losing_harness_or_the_session_ends_stopping() {
    let ends: [fn(&mut App); 3] = [
        |app| app.apply(Update::Disconnected("gone".into())),
        |app| {
            app.apply(Update::SessionChanged {
                session: "s2".into(),
                resumed: true,
            });
        },
        |app| app.session_started("s2".into()),
    ];
    for end in ends {
        let mut app = turn();
        assert_eq!(press(&mut app, KeyCode::Esc), Some(Effect::Interrupt));
        end(&mut app);
        assert!(!app.stopping);
    }
}

#[test]
fn escape_closes_the_slash_menu_before_it_interrupts() {
    let mut app = turn();
    type_text(&mut app, "/st");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.draft.is_empty());
    let held = KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);
    assert_eq!(app.key(held), None, "holding it goes no further");
    assert_eq!(press(&mut app, KeyCode::Esc), Some(Effect::Interrupt));
}

#[test]
fn a_held_ctrl_c_is_one_press() {
    let held = KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    let mut app = turn();
    type_text(&mut app, "draft");
    assert_eq!(control(&mut app, 'c'), Some(Effect::Interrupt));
    assert_eq!(app.key(held), None);
    assert_eq!(app.draft.text(), "draft");
    app.apply(Update::Settled { error: None });
    app.draft.clear();
    assert_eq!(control(&mut app, 'c'), None);
    assert_eq!(app.key(held), None);
    assert_eq!(control(&mut app, 'c'), Some(Effect::Quit));
}

#[test]
fn quitting_says_that_a_turn_is_running() {
    let mut app = turn();
    assert_eq!(control(&mut app, 'd'), None);
    assert_eq!(
        toast(&app),
        "A turn is running · press ctrl+d again to quit"
    );
    assert_eq!(control(&mut app, 'd'), Some(Effect::Quit));
}
