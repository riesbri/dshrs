//! Every command here is a `sh` script: the user's clipboard is never touched.
use super::*;

fn sh(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

fn no_image(_: &Path) -> io::Result<Command> {
    Ok(sh("exit 1"))
}

fn png(path: &Path) -> io::Result<Command> {
    let mut command = sh("printf picture > \"$1\"");
    command.arg("sh").arg(path);
    Ok(command)
}

fn reader(image: fn(&Path) -> io::Result<Command>, text: fn() -> Command) -> Reader {
    Reader {
        image,
        text,
        timeout: Duration::from_secs(10),
        max_text: 16,
        max_image: 16,
        cancelled: Arc::default(),
    }
}

fn text(contents: Result<Contents, String>) -> Result<String, String> {
    contents.map(|contents| match contents {
        Contents::Text(text) => text,
        Contents::Image(_) => panic!("an image"),
    })
}

#[test]
fn an_image_wins_over_text_unless_none_fits() {
    let both = reader(png, || sh("printf words"));
    let Ok(Contents::Image(image)) = both.read(true) else {
        panic!("the image was ignored");
    };
    let path = image.path().to_owned();
    assert_eq!(fs::read(&path).unwrap(), b"picture");
    drop(image);
    assert!(!path.exists());
    assert_eq!(text(both.read(false)).unwrap(), "words");
}

#[test]
fn text_is_read_exactly_when_there_is_no_image() {
    let reader = reader(no_image, || sh("printf 'a\\tb\\r\\ncafé\\n'"));
    assert_eq!(text(reader.read(true)).unwrap(), "a\tb\r\ncafé\n");
}

#[test]
fn clipboard_failures_say_what_to_do() {
    let read = |command: fn() -> Command, images| {
        text(reader(no_image, command).read(images)).unwrap_err()
    };
    assert_eq!(
        read(|| sh("exit 1"), true),
        "The clipboard has no image or text"
    );
    assert_eq!(
        read(|| sh("exit 1"), false),
        "The clipboard has no text, and no more images fit this message"
    );
    assert_eq!(
        read(|| Command::new("no-such-clipboard-tool"), true),
        "Ctrl+V needs no-such-clipboard-tool · paste text with your terminal's own key"
    );
    assert_eq!(
        read(|| sh("printf '\\377'"), true),
        "The clipboard text is not UTF-8"
    );
}

#[test]
fn an_endless_clipboard_is_cut_off() {
    let started = Instant::now();
    assert_eq!(
        text(reader(no_image, || sh("yes")).read(true)).unwrap_err(),
        "The clipboard text exceeds the composer limit"
    );
    let endless = |path: &Path| {
        let mut command = sh("yes > \"$1\"");
        command.arg("sh").arg(path);
        Ok(command)
    };
    assert_eq!(
        text(reader(endless, || sh("exit 1")).read(true)).unwrap_err(),
        "The clipboard image is too large"
    );
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[test]
fn a_silent_clipboard_owner_is_ended_with_its_children() {
    let started = Instant::now();
    let silent = |_: &Path| Ok(sh("sleep 30; true"));
    for (image, command) in [
        (
            no_image as fn(&Path) -> io::Result<Command>,
            (|| sh("sleep 30; true")) as fn() -> Command,
        ),
        (silent, || sh("exit 1")),
    ] {
        let reader = Reader {
            timeout: Duration::from_millis(200),
            ..reader(image, command)
        };
        assert_eq!(text(reader.read(true)).unwrap_err(), SILENT);
    }
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn text_is_read_when_the_image_cannot_be() {
    // The image uses up its own time, not the text's.
    let silent = Reader {
        timeout: Duration::from_secs(2),
        ..reader(|_| Ok(sh("sleep 30; true")), || sh("printf words"))
    };
    assert_eq!(text(silent.read(true)).unwrap(), "words");
    let broken = reader(|_| Err(io::Error::other("no space")), || sh("printf words"));
    assert_eq!(text(broken.read(true)).unwrap(), "words");
    let broken = reader(|_| Err(io::Error::other("no space")), || sh("exit 1"));
    assert_eq!(
        text(broken.read(true)).unwrap_err(),
        "Could not read the clipboard: no space"
    );
}

#[test]
fn text_already_read_does_not_wait_for_a_lingering_tool() {
    let reader = Reader {
        timeout: Duration::from_secs(5),
        ..reader(no_image, || sh("printf words; exec >&-; sleep 30; true"))
    };
    assert_eq!(text(reader.read(true)).unwrap(), "words");
}

/// A command that must be a plain function gets its path from the thread that
/// builds it: the worker is named by the test through this directory.
static TARGET: std::sync::OnceLock<Scratch> = std::sync::OnceLock::new();

fn target() -> PathBuf {
    TARGET
        .get_or_init(|| Scratch::new().unwrap())
        .path()
        .to_owned()
}

#[test]
fn copies_reach_the_native_tool_in_order_and_before_quitting() {
    let native = Native::start(
        || {
            let mut command = sh("sleep 0.1; cat > \"$1/part\"; mv \"$1/part\" \"$1/copied\"");
            command.arg("sh").arg(target());
            command
        },
        Duration::from_secs(10),
    )
    .unwrap();
    for text in ["one", "two", "last → é"] {
        native.send(text);
    }
    drop(native);
    assert_eq!(
        fs::read_to_string(target().join("copied")).unwrap(),
        "last → é"
    );
    let _ = fs::remove_dir_all(target());
}

#[test]
fn a_native_tool_that_hangs_or_is_missing_is_given_up() {
    let started = Instant::now();
    let long = "x".repeat(1024 * 1024);
    write_native(sh("sleep 30; true"), &long, Duration::from_millis(100));
    write_native(sh("exit 1"), &long, Duration::from_secs(10));
    write_native(
        Command::new("no-such-clipboard-tool"),
        &long,
        Duration::from_secs(10),
    );
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[test]
fn a_terminal_is_copied_to_with_osc_52() {
    let mut out = Vec::new();
    out.copy("hello").unwrap();
    assert_eq!(out, b"\x1b]52;c;aGVsbG8=\x07");
}

#[test]
fn a_read_nobody_waits_for_ends_with_its_tool_and_files() {
    static NOTES: std::sync::OnceLock<Scratch> = std::sync::OnceLock::new();
    fn note() -> PathBuf {
        let notes = NOTES.get_or_init(|| Scratch::new().unwrap());
        notes.path().join("note")
    }
    // Each tool says who it is and, for an image, where it writes.
    const TOOL: &str = "echo $$ $2 > \"$1.part\"; mv \"$1.part\" \"$1\"; sleep 30; true";
    fn slow_image(path: &Path) -> io::Result<Command> {
        let mut command = sh(TOOL);
        command.arg("sh").arg(note()).arg(path);
        Ok(command)
    }
    fn slow_text() -> Command {
        let mut command = sh(TOOL);
        command.arg("sh").arg(note());
        command
    }
    for images in [true, false] {
        let job =
            ClipboardJob::read(reader(slow_image, slow_text), images, Waker::detached()).unwrap();
        let started = Instant::now();
        let said = loop {
            if let Ok(said) = fs::read_to_string(note()) {
                break said;
            }
            assert!(started.elapsed() < Duration::from_secs(8));
            thread::sleep(POLL);
        };
        fs::remove_file(note()).unwrap();
        let mut said = said.split_whitespace();
        let id: libc::pid_t = said.next().unwrap().parse().unwrap();
        let written = said.next().map(PathBuf::from);
        assert_eq!(written.is_some(), images);

        let left = Instant::now();
        drop(job);
        assert!(left.elapsed() < FLUSH, "quitting stays prompt");
        // SAFETY: signal 0 only asks whether the process exists.
        assert_eq!(unsafe { libc::kill(id, 0) }, -1, "the tool is gone");
        if let Some(written) = written {
            assert!(!written.parent().unwrap().exists());
        }
    }
    let _ = fs::remove_dir_all(note().parent().unwrap());
}

#[test]
fn linux_uses_the_tool_that_is_there() {
    let pick = |set: &'static [&str], installed: &'static [&str]| {
        linux_tool(
            "wl-copy",
            |name| set.contains(&name),
            |name| installed.contains(&name),
        )
    };
    let both = &["WAYLAND_DISPLAY", "DISPLAY"];
    assert_eq!(pick(both, &["wl-copy", "xclip"]), Some("wl-copy"));
    assert_eq!(pick(both, &["xclip"]), Some("xclip"));
    assert_eq!(pick(both, &[]), Some("wl-copy"));
    assert_eq!(pick(&["WAYLAND_DISPLAY"], &["xclip"]), Some("wl-copy"));
    assert_eq!(pick(&["DISPLAY"], &["wl-copy"]), Some("xclip"));
    assert_eq!(pick(&[], &["wl-copy", "xclip"]), None);
}

#[test]
fn a_program_is_found_only_if_it_can_run() {
    assert!(on_path("sh"));
    assert!(!on_path("no-such-clipboard-tool"));
}
