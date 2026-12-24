//! Programs the composer borrows: the user's editor (Ctrl-G) and the desktop's
//! link opener. Draft text passes through a private temporary directory that is
//! removed as soon as the editor is done.
use std::{
    env, fs, io,
    io::Write,
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const POLL: Duration = Duration::from_millis(20);

/// A directory only this user can read, removed on drop.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> io::Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        // The clock can be too coarse to tell two apart.
        static MADE: AtomicU64 = AtomicU64::new(0);
        let made = MADE.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("dshrs-{}-{stamp}-{made}", std::process::id()));
        // Fails if the path exists, so nobody can have prepared it.
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Scratch {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `$VISUAL`, then `$EDITOR`, then `vi`. The value is a shell command, so
/// `code --wait` works as it does for git.
fn editor_command() -> String {
    ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|name| env::var(name).ok())
        .find(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "vi".into())
}

/// Edits `text` in the user's editor and returns the saved result. The caller
/// must have handed the terminal back first. `tick` runs while the editor is
/// open, so Harness is still served; it returns false to give up.
pub fn edit(text: &str, tick: impl FnMut() -> bool) -> Result<String, String> {
    edit_with(&editor_command(), text, tick)
}

fn edit_with(command: &str, text: &str, mut tick: impl FnMut() -> bool) -> Result<String, String> {
    let failed = |error: io::Error| format!("Could not open the editor: {error}");
    let scratch = Scratch::new().map_err(failed)?;
    let path = scratch.0.join("prompt.md");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(failed)?;
    let mut shell = Command::new("sh");
    shell
        .arg("-c")
        .arg(format!("{command} \"$1\""))
        .arg("sh")
        .arg(&path);
    let status = foreground(shell, &mut tick).map_err(failed)?;
    if !status.success() {
        return Err(format!("The editor failed ({status})"));
    }
    let mut edited = fs::read(&path)
        .map_err(|error| format!("Could not read the edited prompt: {error}"))
        .and_then(|bytes| {
            String::from_utf8(bytes).map_err(|_| "The edited prompt is not UTF-8".to_owned())
        })?;
    // Editors end a file with a newline the prompt did not have.
    if !text.ends_with('\n') && edited.ends_with('\n') {
        edited.pop();
        let returns = |text: &str| text.len() - text.trim_end_matches('\r').len();
        if returns(&edited) > returns(text) {
            edited.pop();
        }
    }
    Ok(edited)
}

/// Opens a web address in the desktop's browser. False over SSH, where that
/// browser would be on the wrong machine.
pub fn open_link(url: &str) -> io::Result<bool> {
    // The transcript only offers these; nothing else may reach the opener.
    if !["http://", "https://"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
    {
        return Err(io::Error::other("not a web address"));
    }
    if env::var_os("SSH_CONNECTION").is_some() {
        return Ok(false);
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    // Reaped off the UI thread: some openers stay as long as the browser.
    thread::spawn(move || child.wait());
    Ok(true)
}

/// Makes `group` the terminal's foreground job. The caller may be in the
/// background at that moment, so SIGTTOU must not stop it.
fn give_terminal(group: libc::pid_t) {
    // SAFETY: plain system calls on this process's own terminal and signal
    // dispositions; safe between fork and exec as well.
    unsafe {
        let previous = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::tcsetpgrp(libc::STDIN_FILENO, group);
        libc::signal(libc::SIGTTOU, previous);
    }
}

/// Runs a program as the terminal's foreground job, in its own process group:
/// Ctrl-C in the editor must not reach dshrs or the Harness beside it.
fn foreground(
    mut command: Command,
    tick: &mut dyn FnMut() -> bool,
) -> io::Result<std::process::ExitStatus> {
    // SAFETY: getpgrp cannot fail; the closure only makes async-signal-safe
    // calls between fork and exec.
    let own = unsafe { libc::getpgrp() };
    unsafe {
        command.pre_exec(|| {
            libc::setpgid(0, 0);
            give_terminal(libc::getpid());
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let result = wait(&mut child, tick);
    give_terminal(own);
    result
}

fn wait(child: &mut Child, tick: &mut dyn FnMut() -> bool) -> io::Result<std::process::ExitStatus> {
    let pid = child.id() as libc::pid_t;
    let mut asked_to_stop = false;
    loop {
        // SAFETY: waitpid on our own child, with a valid out-pointer.
        let stopped = unsafe {
            let mut status = 0;
            libc::waitpid(pid, &mut status, libc::WNOHANG | libc::WUNTRACED) == pid && {
                if libc::WIFSTOPPED(status) {
                    true
                } else {
                    // The exit was collected here, so report it from here.
                    use std::os::unix::process::ExitStatusExt;
                    return Ok(std::process::ExitStatus::from_raw(status));
                }
            }
        };
        if stopped {
            // There is no shell here to bring a suspended editor back.
            unsafe { libc::kill(-pid, libc::SIGCONT) };
        }
        if !tick() && !asked_to_stop {
            asked_to_stop = true;
            unsafe { libc::kill(-pid, libc::SIGHUP) };
        }
        thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, time::Instant};

    #[test]
    fn an_edited_draft_comes_back_without_the_editors_final_newline() {
        let edit = |command: &str, text: &str| edit_with(command, text, || true);
        assert_eq!(
            edit("append() { echo ' world' >> \"$1\"; }; append", "hello").unwrap(),
            "hello world"
        );
        assert_eq!(edit("true", "kept\n").unwrap(), "kept\n");
        let ends = "ends() { echo >> \"$1\"; }; ends";
        assert_eq!(edit(ends, "a\tb\r").unwrap(), "a\tb\r");
        let ends = "ends() { printf '\\r\\n' >> \"$1\"; }; ends";
        assert_eq!(edit(ends, "a").unwrap(), "a");
        assert_eq!(edit(ends, "a\r").unwrap(), "a\r");
        assert!(edit("false", "x").unwrap_err().contains("editor failed"));
        assert!(edit("no-such-editor-here 2>/dev/null", "x").is_err());
    }

    #[test]
    fn the_editor_is_ended_when_the_frontend_is_stopping() {
        let started = Instant::now();
        assert!(edit_with("sleep 30; true", "x", || false).is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn scratch_directories_made_at_once_are_apart() {
        let together = std::sync::Barrier::new(8);
        let failed = std::sync::atomic::AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..200 {
                        together.wait();
                        if Scratch::new().is_err() {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert_eq!(failed.into_inner(), 0);
    }

    #[test]
    fn scratch_files_are_private_and_removed() {
        let scratch = Scratch::new().unwrap();
        let path = scratch.0.clone();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::write(path.join("x"), "x").unwrap();
        drop(scratch);
        assert!(!path.exists());
    }
}
