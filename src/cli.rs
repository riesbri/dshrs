use std::{
    env,
    path::{Path, PathBuf},
};

pub const USAGE: &str = "\
Usage: dshrs [options] [PROMPT]
       dshrs setup | doctor | update [--check] | rollback | --version

  PROMPT                  Send this as the first message (quote it)

Options:
  --model PROVIDER/MODEL  Harness route (or DSHRS_MODEL/configured default)
  --dsh PATH              Harness executable (default: DeepSeek Harness Desktop's if
                          installed, else managed; DSHRS_DSH overrides)
  --profile NAME          Harness profile to launch (default: sdk)
  --home DIR              Harness home, passed as DSH_HOME (default: Harness's own)
  -c, --continue          Reopen the latest session of this directory
  --resume [SESSION]      Reopen a persisted session from that home, or choose one
  --patch FILE            Extra Harness patch layer, e.g. another profile's cordis.patch.yml
                          with its provider routes (repeatable)
  --no-bridge             Do not load the interrupt/history plugin into Harness
  -h, --help              Show this help

Environment:
  DSHRS_HARNESS           auto, desktop or managed: which installed Harness to use
  DSHRS_DESKTOP_APP       Path of DeepSeek Harness.app outside Applications
  DSHRS_THEME             tide, ember, paper or contrast, over the /theme choice
                          (NO_COLOR disables color)
  VISUAL, EDITOR          Editor that ctrl+g opens the prompt in (default: vi)
  DSHRS_SMOOTH_SCROLL     0 to move PageUp/PageDown at once instead of gliding
  DSHRS_WHALE             static for a still new-session whale, off to hide it
  DSHRS_WARM_START        off (or 0) to not keep a Harness ready for the next launch
  DSHRS_VOICE_MODEL       Deepgram model for dictation (default: nova-3)
  DSHRS_STARTUP_REPORT    New file path for a private startup timing summary
                          (see docs/startup-report.md; never overwritten)";

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub dsh: String,
    pub profile: String,
    pub home: Option<PathBuf>,
    pub provider: String,
    pub model: String,
    pub resume: Option<String>,
    /// First message, sent once the session is ready.
    pub prompt: Option<String>,
    /// Reopen the latest session of this directory.
    pub continue_latest: bool,
    /// Open the session picker at startup.
    pub pick_session: bool,
    /// Extra `--patch` layers passed to Harness, in order.
    pub patches: Vec<PathBuf>,
    /// Load the dshrs-bridge Harness plugin (interrupt and history).
    pub bridge: bool,
}

impl Options {
    /// An explicit session ID reopens through the SDK; the other two
    /// resume paths wait for a session list in the frontend.
    pub(crate) fn starts_empty(&self) -> bool {
        self.resume.is_none()
            && !self.pick_session
            && !self.continue_latest
            && self.prompt.is_none()
    }
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Options),
    Help,
}

pub fn parse(
    args: &[String],
    configured_model: impl FnOnce(Option<&Path>) -> Result<Option<String>, String>,
) -> Result<Parsed, String> {
    let mut dsh = env::var("DSHRS_DSH").unwrap_or_else(|_| "dsh".into());
    let mut profile = "sdk".to_owned();
    let mut home = None;
    let mut route = env::var("DSHRS_MODEL").ok();
    let mut resume = None;
    let mut prompt = None;
    let mut continue_latest = false;
    let mut pick_session = false;
    let mut only_prompt = false;
    let mut bridge = true;
    let mut patches = Vec::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if only_prompt || !arg.starts_with('-') {
            if prompt.replace(arg.clone()).is_some() {
                return Err(format!(
                    "unexpected argument {arg:?}; quote a prompt of several words"
                ));
            }
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        let bare_resume = flag == "--resume"
            && inline.is_none()
            && args.peek().is_none_or(|next| next.starts_with('-'));
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next_if(|next| !next.starts_with('-')).cloned())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        if inline.is_some() && matches!(flag, "--no-bridge" | "--help" | "--continue") {
            return Err(format!("{flag} does not take a value"));
        }
        match flag {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--dsh" => dsh = value()?,
            "--profile" => profile = value()?,
            "--home" => home = Some(PathBuf::from(value()?)),
            "--model" => route = Some(value()?),
            "--" => only_prompt = true,
            "-c" | "--continue" => continue_latest = true,
            "--resume" if bare_resume => pick_session = true,
            "--resume" => resume = Some(value()?),
            "--no-bridge" => bridge = false,
            "--patch" => patches.push(PathBuf::from(value()?)),
            other => return Err(format!("unexpected argument {other:?}")),
        }
    }
    if usize::from(resume.is_some()) + usize::from(continue_latest) + usize::from(pick_session) > 1
    {
        return Err("use one of --continue and --resume".into());
    }
    if pick_session && prompt.is_some() {
        return Err("a prompt needs --continue or --resume SESSION, not the session list".into());
    }
    if !bridge && (continue_latest || pick_session) {
        return Err("--no-bridge cannot list sessions; use --resume SESSION".into());
    }
    if prompt
        .as_ref()
        .is_some_and(|prompt| prompt.trim().is_empty())
    {
        prompt = None;
    }
    let route = match route {
        Some(route) => Some(route),
        None => configured_model(home.as_deref())?,
    }
    .ok_or("--model PROVIDER/MODEL is required; configure a default with `dshrs setup`")?;
    let (provider, model) = route
        .split_once('/')
        .filter(|(provider, model)| {
            !provider.is_empty() && !model.is_empty() && !route.contains(char::is_whitespace)
        })
        .ok_or_else(|| format!("--model expects PROVIDER/MODEL, got {route:?}"))?;
    Ok(Parsed::Run(Options {
        dsh,
        profile,
        home,
        provider: provider.into(),
        model: model.into(),
        resume,
        prompt,
        continue_latest,
        pick_session,
        patches,
        bridge,
    }))
}

/// Generate a copyable POSIX-shell command from the original launch options.
/// Don't print an approximate command for paths/IDs that cannot be represented safely.
pub fn resume_hint(options: &Options, explicit_dsh: bool, session: &str) -> Option<String> {
    resume_command(options, explicit_dsh, session).map(|command| command.hint)
}

/// The argv form of the same resume command. Herdr restores a pane with this,
/// so it shares one builder with the printed hint and the two cannot drift.
pub(crate) fn resume_argv(
    options: &Options,
    explicit_dsh: bool,
    session: &str,
) -> Option<Vec<String>> {
    resume_command(options, explicit_dsh, session).map(|command| command.argv)
}

/// The same launch options in both forms: the shell text a person can copy and
/// the argument vector an external host can execute.
struct ResumeCommand {
    argv: Vec<String>,
    hint: String,
}

impl ResumeCommand {
    fn new() -> Self {
        Self {
            argv: vec!["dshrs".into()],
            hint: "dshrs".into(),
        }
    }

    fn value(&mut self, flag: &str, text: &str) -> Option<()> {
        if text.chars().any(char::is_control) {
            return None;
        }
        self.hint.push(' ');
        self.hint.push_str(flag);
        if text.starts_with('-') {
            // The parser takes a value that starts with '-' only inline, so
            // both the printed hint and the argv use `--flag=value`.
            self.hint.push('=');
            self.hint.push_str(&shell_word(text));
            self.argv.push(format!("{flag}={text}"));
        } else {
            self.hint.push(' ');
            self.hint.push_str(&shell_word(text));
            self.argv.push(flag.to_owned());
            self.argv.push(text.to_owned());
        }
        Some(())
    }

    fn flag(&mut self, flag: &str) {
        self.hint.push(' ');
        self.hint.push_str(flag);
        self.argv.push(flag.to_owned());
    }
}

fn shell_word(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-./_:@+".contains(&b))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn resume_command(options: &Options, explicit_dsh: bool, session: &str) -> Option<ResumeCommand> {
    let mut command = ResumeCommand::new();
    command.value(
        "--model",
        &format!("{}/{}", options.provider, options.model),
    )?;
    if explicit_dsh {
        command.value("--dsh", &options.dsh)?;
    }
    if options.profile != "sdk" {
        command.value("--profile", &options.profile)?;
    }
    if let Some(home) = &options.home {
        command.value("--home", home.to_str()?)?;
    }
    for patch in &options.patches {
        command.value("--patch", patch.to_str()?)?;
    }
    if !options.bridge {
        command.flag("--no-bridge");
    }
    command.value("--resume", session)?;
    Some(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[String]) -> Result<Parsed, String> {
        super::parse(args, |_| Ok(None))
    }

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn only_a_fresh_launch_starts_empty() {
        for extra in [
            "",
            "hello",
            "-c",
            "--resume",
            "--resume previous",
            "--continue hello",
        ] {
            let Parsed::Run(options) =
                parse(&args(&format!("--model fixture/demo {extra}"))).unwrap()
            else {
                panic!("expected a launch");
            };
            assert_eq!(options.starts_empty(), extra.is_empty(), "{extra}");
        }
    }

    #[test]
    fn resume_hint_round_trips_posix_arguments_without_expansion() {
        let options = Options {
            dsh: "./tool's $bin".into(),
            profile: "test SDK".into(),
            home: Some("./home with spaces é".into()),
            provider: "laboratory".into(),
            model: "lab/namespaced".into(),
            resume: Some("previous".into()),
            prompt: None,
            continue_latest: false,
            pick_session: false,
            patches: vec!["./patch A.yml".into(), "-patch;literal.yml".into()],
            bridge: false,
        };
        let hint = resume_hint(&options, true, "next-id").unwrap();
        let argv = resume_argv(&options, true, "next-id").unwrap();
        let output = std::process::Command::new("sh")
            .env_clear()
            .args([
                "-c",
                &format!(
                    "set -- {}; printf '%s\\n' \"$@\"",
                    hint.strip_prefix("dshrs ").unwrap()
                ),
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let args: Vec<_> = std::str::from_utf8(&output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        let mut expected = options;
        expected.resume = Some("next-id".into());
        assert_eq!(parse(&args), Ok(Parsed::Run(expected)));
        // The hinted command and the argv the host executes select the same
        // options; only the argv form drops POSIX quoting and the first word.
        assert_eq!(parse(&argv[1..]), parse(&args));
        assert_eq!(argv[0], "dshrs");
        assert!(
            argv.iter()
                .any(|argument| argument == "--patch=-patch;literal.yml")
        );
        let Ok(Parsed::Run(parsed)) = parse(&args) else {
            unreachable!()
        };
        assert!(resume_hint(&parsed, true, "bad\u{1b}id").is_none());
        assert!(resume_argv(&parsed, true, "bad\u{1b}id").is_none());
        assert!(
            !resume_hint(&parsed, false, "next-id")
                .unwrap()
                .contains(" --dsh")
        );
    }

    #[test]
    fn resume_hint_keeps_its_printed_form() {
        let options = Options {
            dsh: "/opt/My Tools/dsh".into(),
            profile: "work".into(),
            home: Some("-odd home".into()),
            provider: "lab".into(),
            model: "m".into(),
            resume: None,
            prompt: None,
            continue_latest: false,
            pick_session: false,
            patches: vec!["-patch.yml".into()],
            bridge: false,
        };
        assert_eq!(
            resume_hint(&options, true, "session 1").unwrap(),
            "dshrs --model lab/m --dsh '/opt/My Tools/dsh' --profile work \
             --home='-odd home' --patch=-patch.yml --no-bridge --resume 'session 1'"
        );
    }

    #[test]
    fn flags_and_their_values() {
        let Ok(Parsed::Run(options)) = parse(&args(
            "--model deepseek-official/deepseek-v4-flash --home /tmp/h --resume=abc --dsh ./dsh",
        )) else {
            panic!()
        };
        assert_eq!(options.provider, "deepseek-official");
        assert_eq!(options.model, "deepseek-v4-flash");
        assert_eq!(options.home, Some(PathBuf::from("/tmp/h")));
        assert_eq!(options.resume.as_deref(), Some("abc"));
        assert_eq!(options.dsh, "./dsh");
        assert_eq!(options.profile, "sdk");
        let Ok(Parsed::Run(patched)) = parse(&args("--model a/b --patch one.yml --patch=two.yml"))
        else {
            panic!()
        };
        assert_eq!(
            patched.patches,
            [PathBuf::from("one.yml"), PathBuf::from("two.yml")]
        );

        assert_eq!(parse(&args("-h")), Ok(Parsed::Help));
        assert!(
            parse(&args("--model nomodel"))
                .unwrap_err()
                .contains("PROVIDER/MODEL")
        );
        assert!(parse(&args("--model a/b --bogus")).is_err());
        assert!(
            parse(&args("--model a/b --home"))
                .unwrap_err()
                .contains("needs a value")
        );
        // A valued boolean is refused rather than silently accepted...
        assert!(parse(&args("--model a/b --no-bridge=false")).is_err());
        // ...and a missing value never consumes the next flag.
        assert!(parse(&args("--model a/b --home --no-bridge")).is_err());
    }

    #[test]
    fn an_unquoted_five_word_prompt_asks_for_quotes() {
        assert_eq!(
            parse(&args("fix the bug in main")),
            Err("unexpected argument \"the\"; quote a prompt of several words".into())
        );
    }

    #[test]
    fn prompts_and_session_choices() {
        let run = |list: &[&str]| {
            let mut all = vec!["--model".to_owned(), "a/b".to_owned()];
            all.extend(list.iter().map(|arg| (*arg).to_owned()));
            match parse(&all) {
                Ok(Parsed::Run(options)) => Ok(options),
                Ok(Parsed::Help) => panic!("help"),
                Err(error) => Err(error),
            }
        };
        assert_eq!(run(&["fix it"]).unwrap().prompt.as_deref(), Some("fix it"));
        let dashed = run(&["-c", "--", "-x is broken"]).unwrap();
        assert_eq!(dashed.prompt.as_deref(), Some("-x is broken"));
        assert!(dashed.continue_latest);
        assert!(run(&["--resume"]).unwrap().pick_session);
        assert!(run(&["--resume", "--home", "/h"]).unwrap().pick_session);
        let resumed = run(&["--resume", "id", "go on"]).unwrap();
        assert_eq!(
            (resumed.resume.as_deref(), resumed.prompt.as_deref()),
            (Some("id"), Some("go on"))
        );
        for refused in [
            &["fix", "it"][..],
            &["-c", "--resume"],
            &["-c", "--resume", "id"],
            &["--continue=yes"],
            &["--resume="],
            &["-c", "--no-bridge"],
            &["go", "--resume"],
        ] {
            assert!(run(refused).is_err(), "{refused:?}");
        }
    }
}
