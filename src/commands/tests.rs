use super::*;

#[test]
fn command_names_preserve_first_advertised_spelling_for_every_variant() {
    for (command, expected) in [
        (Command::Help, "/help"),
        (Command::History, "/history"),
        (Command::Find, "/find"),
        (Command::Clear, "/clear"),
        (Command::New, "/new"),
        (Command::Status, "/status"),
        (Command::Resume, "/resume"),
        (Command::Cd, "/cd"),
        (Command::Image, "/image"),
        (Command::Attach, "/attach"),
        (Command::Detach, "/detach"),
        (Command::Providers, "/providers"),
        (Command::Model, "/model"),
        (Command::UpdateCatalog, "/update-catalog"),
        (Command::Theme, "/theme"),
        (Command::Reasoning, "/reasoning"),
        (Command::Thinking, "/thinking"),
        (Command::View, "/view"),
        (Command::Diffs, "/diffs"),
        (Command::Session, "/session"),
        (Command::Sessions, "/sessions"),
        (Command::Turns, "/turns"),
        (Command::Older, "/older"),
        (Command::Work, "/work"),
        (Command::Usage, "/usage"),
        (Command::Context, "/context"),
        (Command::Cache, "/cache"),
        (Command::Todos, "/todos"),
        (Command::Skills, "/skills"),
        (Command::Enter, "/enter"),
        (Command::Queue, "/queue"),
        (Command::Quit, "/quit"),
        (Command::Compact, "/compact"),
        (Command::Plan, "/plan"),
        (Command::Permission, "/permissions"),
        (Command::Goal, "/goal"),
        (Command::Feedback, ""),
        (Command::Export, ""),
        (Command::Voice, "/voice"),
        (Command::Settings, "/settings"),
    ] {
        assert_eq!(command.name(), expected, "{command:?}");
    }
    // `/model` precedes `/models` in COMMANDS, so Model keeps `/model` as
    // its completion name while `/models` still resolves to Model.
    assert_eq!(Command::Model.name(), "/model");
    assert_eq!(exact("/models").unwrap().command, Command::Model);
    // The advertised name stays `/permissions`; the SDK wire spelling is
    // still the canonical singular `/permission` for the supported form.
    assert_eq!(Command::Permission.name(), "/permissions");
    assert_eq!(
        exact("/permissions").unwrap().native_form(),
        NativeForm::PermissionPicker
    );
    assert_eq!(
        exact("/permissions read-only").unwrap().native_text(),
        "/permission read-only"
    );
}

#[test]
fn settings_is_advertised_local_and_usage_checked() {
    assert_eq!(
        COMMANDS
            .iter()
            .find(|(command, _, _)| *command == Command::Settings),
        Some(&(
            Command::Settings,
            "/settings",
            "Configure reviewed Harness settings"
        ))
    );
    assert!(!Command::Settings.native());
    assert_eq!(Command::Settings.local_usage(""), None);
    assert_eq!(Command::Settings.local_usage("extra"), Some("/settings"));
    let names: Vec<_> = suggestions("/settings")
        .into_iter()
        .map(|(_, name, _)| name)
        .collect();
    assert_eq!(names[0], "/settings");
    let prefix: Vec<_> = suggestions("/se")
        .into_iter()
        .map(|(_, name, _)| name)
        .collect();
    assert_eq!(
        prefix.iter().take(3).copied().collect::<Vec<_>>(),
        ["/sessions", "/session", "/settings"]
    );
    assert_eq!(
        exact("/settings").map(|invocation| (invocation.command, invocation.argument)),
        Some((Command::Settings, ""))
    );
    assert_eq!(
        exact(" /SETTINGS  extra ").map(|invocation| (invocation.command, invocation.argument)),
        Some((Command::Settings, "extra"))
    );
}

#[test]
fn permissions_is_advertised_and_both_compatibility_names_remain_accepted() {
    let advertised: Vec<_> = suggestions("/permissions")
        .iter()
        .map(|(_, name, _)| *name)
        .collect();
    assert_eq!(advertised, ["/permissions"]);
    assert!(
        suggestions("/permission")
            .iter()
            .all(|(_, name, _)| *name != "/permission"),
        "the singular name must stay hidden from completion"
    );
    for (line, argument) in [
        ("/permissions", ""),
        ("/permissions read-only", "read-only"),
        ("/permission", ""),
        ("/permission read-only", "read-only"),
        ("/权限", ""),
        ("/权限 read-only", "read-only"),
    ] {
        let input = exact(line).unwrap();
        assert_eq!(input.command, Command::Permission, "{line}");
        assert_eq!(input.argument, argument, "{line}");
    }
    assert_eq!(
        exact("/permissions read-only").unwrap().native_text(),
        "/permission read-only"
    );
    assert_eq!(
        exact("/权限 read-only").unwrap().native_text(),
        "/权限 read-only"
    );
}

#[test]
fn native_forms_match_sdk_dispatch() {
    use NativeForm::*;

    for (line, expected) in [
        ("/compact", Supported),
        ("/CoMpAcT  ", Supported),
        ("/COMPACT now", Usage("/compact")),
        ("/compact\u{feff}now", Usage("/compact")),
        ("/compact\u{0085}", InvalidSeparator),
        ("/PERMISSION", PermissionPicker),
        ("/PERMISSIONS", PermissionPicker),
        ("/permission read-only", Supported),
        ("/permissions read-only", Supported),
        ("/PLAN", Supported),
        ("/plan off", Supported),
        ("/GOAL", Supported),
        ("/Goal work", Supported),
        ("/help", Frontend),
        ("/目标 工作", Supported),
        ("/计划", Supported),
        ("/压缩", Supported),
        ("/压缩 now", Usage("/compact")),
        ("/权限", PermissionPicker),
        ("/权限 read-only", Supported),
        ("/permissions", PermissionPicker),
        ("/FEEDBACK", Unsupported),
        ("/反馈 text", Unsupported),
        ("/EXPORT file", Unsupported),
        ("/导出", Unsupported),
    ] {
        assert_eq!(exact(line).unwrap().native_form(), expected, "{line}");
    }
}

#[test]
fn only_the_english_native_name_is_normalized_on_the_wire() {
    for (typed, wire) in [
        ("  /PLAN\t Off /PLAN  ", "  /plan\t Off /PLAN  "),
        (
            "/GoAl \"Preserve  Unicode 雪\"",
            "/goal \"Preserve  Unicode 雪\"",
        ),
        ("/PeRmIsSiOn Custom-Preset", "/permission Custom-Preset"),
        ("/PERMISSIONS Custom-Preset", "/permission Custom-Preset"),
        ("/CoMpAcT\u{feff}", "/compact\u{feff}"),
        ("/目标\t保留  Case", "/目标\t保留  Case"),
        ("/计划 OFF extra", "/计划 OFF extra"),
        ("/权限 Read-Only", "/权限 Read-Only"),
        (" /压缩 ", " /压缩 "),
    ] {
        assert_eq!(exact(typed).unwrap().native_text(), wire, "{typed}");
    }
}

#[test]
fn exact_names_match_popup_and_preserve_argument_remainders() {
    for (command, name, _) in COMMANDS {
        let uppercase = name.to_ascii_uppercase();
        assert_eq!(suggestions(&uppercase)[0].1, name);
        let input = format!("  {uppercase}\u{2003}  \"雪  A/a\"\t  ");
        let parsed = exact(&input).unwrap();
        assert_eq!(parsed.command, command, "{input}");
        assert_eq!(parsed.argument, "\"雪  A/a\"", "{input}");
    }
    for name in [
        "/unknown",
        "/MoDe fixture/fixture",
        "/ＳＴＡＴＵＳ x",
        "/SKILLS",
    ] {
        assert_eq!(exact(name), None, "{name}");
    }
    assert!(suggestions("/SKILLS").is_empty());
}

#[test]
fn queue_takes_only_clear_and_stays_a_frontend_command() {
    assert_eq!(suggestions("/queue")[0].1, "/queue");
    assert!(suggestions("/queue")[0].2.contains("/queue clear"));
    for (line, argument) in [("/queue", ""), (" /QUEUE  clear ", "clear")] {
        let parsed = exact(line).unwrap();
        assert_eq!(
            (parsed.command, parsed.argument),
            (Command::Queue, argument)
        );
        assert_eq!(parsed.native_form(), NativeForm::Frontend);
        assert_eq!(Command::Queue.local_usage(argument), None);
    }
    for argument in ["Clear", "clear now", "all"] {
        assert_eq!(Command::Queue.local_usage(argument), Some("/queue [clear]"));
    }
    // `/enter` keeps its two modes; `queue clear` is not one of them.
    assert_eq!(
        Command::Enter.local_usage("queue clear"),
        Some("/enter [queue|steer]")
    );
    assert_eq!(Command::Enter.local_usage("queue"), None);
    assert!(!Command::Queue.needs_argument());
}

#[test]
fn prefix_matches_rank_before_substring_matches() {
    let names: Vec<_> = suggestions("/hi")
        .iter()
        .map(|(_, name, _)| *name)
        .collect();
    assert_eq!(names, ["/history", "/thinking"]);
    assert_eq!(suggestions("/session")[0].1, "/session");
    assert_eq!(suggestions("/model")[0].1, "/model");
    assert!(suggestions("/help me").is_empty());
    assert!(suggestions("hello").is_empty());
    assert!(Command::Compact.native() && !Command::New.native());
    for (line, command, argument) in [
        ("/exit", Command::Quit, ""),
        ("/quit", Command::Quit, ""),
        (" /new ", Command::New, ""),
        ("/cd  ../x ", Command::Cd, "../x"),
        ("/compact", Command::Compact, ""),
        ("/model x", Command::Model, "x"),
        ("/models", Command::Model, ""),
    ] {
        let parsed = exact(line).unwrap();
        assert_eq!((parsed.command, parsed.argument), (command, argument));
    }
}
