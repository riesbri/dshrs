//! Versioned dshrs and Harness installs. Each dshrs version runs the Harness
//! its manifest pins, so selecting a dshrs version selects its Harness too.
use serde_json::Value;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MANIFEST_TEXT: &str = include_str!("../distribution/compatibility.json");

#[derive(Clone, Debug)]
pub struct Manifest {
    pub schema_version: u32,
    pub github_repository: String,
    pub frontend_version: String,
    pub harness_package: String,
    pub harness_version: String,
    pub harness_source_commit: String,
    pub node_requirement: String,
    pub supported_platforms: Vec<String>,
    pub sdk_bridge_compatibility: String,
    pub release_channel: String,
}

pub fn manifest() -> io::Result<Manifest> {
    let manifest = parse_manifest(MANIFEST_TEXT)?;
    if manifest.sdk_bridge_compatibility != crate::bridge::COMPATIBILITY_ID {
        return Err(io::Error::other(format!(
            "Compatibility manifest bridge identifier {} does not match this binary {}.",
            manifest.sdk_bridge_compatibility,
            crate::bridge::COMPATIBILITY_ID
        )));
    }
    if manifest.frontend_version != env!("CARGO_PKG_VERSION") {
        return Err(io::Error::other(format!(
            "Compatibility manifest is for dshrs {}, but this binary is {}.",
            manifest.frontend_version,
            env!("CARGO_PKG_VERSION")
        )));
    }
    Ok(manifest)
}

fn parse_manifest(text: &str) -> io::Result<Manifest> {
    let value: Value = serde_json::from_str(text).map_err(io::Error::other)?;
    let string = |key: &str| {
        value[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other(format!("Compatibility manifest is missing {key}.")))
    };
    let manifest = Manifest {
        schema_version: value["schema_version"].as_u64().unwrap_or_default() as u32,
        github_repository: string("github_repository")?,
        frontend_version: string("frontend_version")?,
        harness_package: string("harness_package")?,
        harness_version: string("harness_version")?,
        harness_source_commit: string("harness_source_commit")?,
        node_requirement: string("node_requirement")?,
        supported_platforms: value["supported_platforms"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .ok_or_else(|| {
                io::Error::other("Compatibility manifest is missing supported_platforms.")
            })?,
        sdk_bridge_compatibility: string("sdk_bridge_compatibility")?,
        release_channel: string("release_channel")?,
    };
    if manifest.schema_version != 1 {
        return Err(io::Error::other(
            "Unsupported compatibility manifest schema.",
        ));
    }
    Ok(manifest)
}

pub fn root() -> io::Result<PathBuf> {
    if cfg!(target_os = "macos") {
        if let Some(base) = env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(base).join("dshrs"));
        }
        let home = env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set."))?;
        Ok(PathBuf::from(home).join("Library/Application Support/dshrs"))
    } else {
        let base = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
            .ok_or_else(|| io::Error::other("Neither XDG_DATA_HOME nor HOME is set."))?;
        Ok(base.join("dshrs"))
    }
}

pub fn state_dir() -> io::Result<PathBuf> {
    if cfg!(target_os = "macos") {
        Ok(root()?.join("state"))
    } else {
        let base = env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
            .ok_or_else(|| io::Error::other("Neither XDG_STATE_HOME nor HOME is set."))?;
        Ok(base.join("dshrs"))
    }
}

fn runtime_dir(version: &str) -> io::Result<PathBuf> {
    if version.is_empty()
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
    {
        return Err(io::Error::other(
            "Invalid managed Harness version identifier.",
        ));
    }
    Ok(root()?.join("runtimes").join(format!("harness-{version}")))
}

/// The managed Harness this dshrs version runs, once `setup` has installed it.
pub fn selected_harness() -> io::Result<Option<PathBuf>> {
    let dsh = runtime_dir(&manifest()?.harness_version)?.join("node_modules/.bin/dsh");
    Ok(dsh.is_file().then_some(dsh))
}

fn platform_target(os: &str, arch: &str) -> &'static str {
    match (os, arch) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        _ => "unsupported",
    }
}

fn current_platform() -> &'static str {
    platform_target(env::consts::OS, env::consts::ARCH)
}

/// Whether an update can run here. Its Harness version may differ: a managed
/// install provisions it first, and Desktop brings its own.
fn installable(candidate: &Manifest, current: &Manifest, platform: &str) -> bool {
    candidate.harness_package == current.harness_package
        && candidate
            .supported_platforms
            .iter()
            .any(|target| target == platform)
}

fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    fn component(value: &str) -> Option<u64> {
        if (value.len() > 1 && value.starts_with('0')) || !value.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        value.parse().ok()
    }

    let mut parts = version.split('.');
    let parsed = (
        component(parts.next()?)?,
        component(parts.next()?)?,
        component(parts.next()?)?,
    );
    parts.next().is_none().then_some(parsed)
}

fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering> {
    Some(parse_version(left)?.cmp(&parse_version(right)?))
}

fn select_release(text: &str, channel: &str) -> io::Result<String> {
    if !matches!(channel, "preview" | "stable") {
        return Err(io::Error::other(format!(
            "Unsupported release channel: {channel}."
        )));
    }
    let releases: Vec<Value> = serde_json::from_str(text).map_err(io::Error::other)?;
    releases
        .iter()
        .filter_map(|release| {
            let draft = release["draft"].as_bool()?;
            let prerelease = release["prerelease"].as_bool()?;
            if draft || (channel == "stable" && prerelease) {
                return None;
            }
            let version = release["tag_name"].as_str()?.strip_prefix('v')?;
            Some((parse_version(version)?, version))
        })
        .max_by_key(|(parts, _)| *parts)
        .map(|(_, version)| version.to_owned())
        .ok_or_else(|| io::Error::other(format!("No valid published {channel} release found.")))
}

/// A quiet HTTPS-only download. Public releases need nothing else.
pub(crate) fn curl() -> Command {
    let mut command = Command::new("curl");
    command.args([
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--retry",
        "2",
        "--connect-timeout",
        "15",
    ]);
    command.stdin(Stdio::null());
    command
}

fn latest_release(manifest: &Manifest) -> io::Result<String> {
    let output = curl()
        .args(["-H", "Accept: application/vnd.github+json"])
        .arg(format!(
            "https://api.github.com/repos/{}/releases?per_page=100",
            manifest.github_repository
        ))
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "Could not read the releases of {}. Check your connection and retry.",
            manifest.github_repository
        )));
    }
    let text = std::str::from_utf8(&output.stdout).map_err(io::Error::other)?;
    select_release(text, &manifest.release_channel)
}

/// Downloads one archive and its checksum into `stage`.
fn download_release(repo: &str, version: &str, archive: &str, stage: &Path) -> io::Result<()> {
    for file in [archive.to_owned(), format!("{archive}.sha256")] {
        let status = curl()
            .arg("-o")
            .arg(stage.join(&file))
            .arg(format!(
                "https://github.com/{repo}/releases/download/v{version}/{file}"
            ))
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "Could not download {file}. Check your connection and retry."
            )));
        }
    }
    Ok(())
}

fn node_version() -> Option<String> {
    let out = Command::new("node").arg("--version").output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .trim_start_matches('v')
            .to_owned()
    })
}

fn version_tuple(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.split('-').next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn node_satisfies(version: &str, requirement: &str) -> bool {
    if version.contains('-') {
        return false;
    }
    let Some(version) = version_tuple(version) else {
        return false;
    };
    requirement.split("||").any(|clause| {
        let mut saw_bound = false;
        for token in clause.split_whitespace() {
            let (operator, bound) = if let Some(bound) = token.strip_prefix(">=") {
                (">=", bound)
            } else if let Some(bound) = token.strip_prefix("<=") {
                ("<=", bound)
            } else if let Some(bound) = token.strip_prefix('<') {
                ("<", bound)
            } else if let Some(bound) = token.strip_prefix('>') {
                (">", bound)
            } else {
                return false;
            };
            let Some(bound) = version_tuple(bound) else {
                return false;
            };
            let matched = match operator {
                ">=" => version >= bound,
                "<=" => version <= bound,
                "<" => version < bound,
                ">" => version > bound,
                _ => return false,
            };
            if !matched {
                return false;
            }
            saw_bound = true;
        }
        saw_bound
    })
}

pub fn doctor() -> io::Result<String> {
    let m = manifest()?;
    let home = root()?;
    let selected = selected_harness()?;
    let runtime_check = selected.as_ref().and_then(|path| {
        Command::new(path)
            .arg("--version")
            .env("DSH_HOME", home.join("harness-home"))
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    });
    let runtime_compatibility = if runtime_check.as_deref() == Some(m.harness_version.as_str()) {
        "ready"
    } else if selected.is_some() {
        "wrong version or not runnable; run setup"
    } else {
        "not installed"
    };
    let desktop = crate::desktop::selected();
    let node = node_version();
    let mut lines = vec![
        format!("Platform: {} ({})", env::consts::OS, current_platform()),
        format!("dshrs: {}", env!("CARGO_PKG_VERSION")),
        format!(
            "Compatible Harness: {} (source {})",
            m.harness_version, m.harness_source_commit
        ),
        format!("Harness runtime check: {runtime_compatibility}"),
        match &desktop {
            Ok(Some(desktop)) => format!(
                "Desktop app: {} at {} (used for launches)",
                desktop.version,
                desktop.app.display()
            ),
            Ok(None) => "Desktop app: not used".into(),
            Err(error) => format!("Desktop app: {error}"),
        },
        format!(
            "Node.js: {} (required {})",
            node.as_deref().unwrap_or("not found"),
            m.node_requirement
        ),
        format!("Managed data: {}", home.display()),
        format!("Diagnostic state: {}", state_dir()?.display()),
        format!(
            "Managed Harness: {}",
            selected
                .as_deref()
                .map_or("missing".to_owned(), |p| p.display().to_string())
        ),
        format!("SDK/bridge contract: {}", m.sdk_bridge_compatibility),
        format!("Harness launch: {}", crate::optimization::DESCRIPTION),
        format!("Warm start: {}", crate::spare::status()),
        format!(
            "Provider/model default: {}",
            if env::var_os("DSHRS_MODEL").is_some() || configured_model()?.is_some() {
                "available"
            } else if matches!(desktop, Ok(Some(_))) {
                "Desktop's default model"
            } else {
                "not configured; run setup or use /providers"
            }
        ),
        format!("Release channel: {}", m.release_channel),
    ];
    if current_platform() == "unsupported" {
        lines.push(
            "Missing prerequisite: this OS/architecture is not in the compatibility manifest."
                .into(),
        );
    }
    if let Ok(Some(desktop)) = &desktop {
        lines.extend(desktop.mismatch(&m.harness_version));
        lines.push(format!(
            "Harness user data: {} (shared with Desktop)",
            crate::desktop::default_home()?.display()
        ));
        let earlier = home.join("harness-home");
        if crate::desktop::has_sessions(&earlier) {
            lines.push(format!(
                "Earlier managed sessions: {} (open with {}=managed)",
                earlier.display(),
                crate::desktop::CHOICE_ENV
            ));
        }
        return Ok(report(&lines));
    }
    if node
        .as_deref()
        .is_none_or(|v| !node_satisfies(v, &m.node_requirement))
    {
        lines.push("Missing prerequisite: install a supported Node.js runtime and npm to provision Harness.".into());
    }
    if selected.is_none() {
        lines.push("Recovery: run `dshrs setup` to install the pinned managed Harness.".into());
    }
    lines.push(format!(
        "Harness user data: {}",
        home.join("harness-home").display()
    ));
    Ok(report(&lines))
}

/// Paths, versions and recorded reasons may hold anything (ADR 0016).
fn report(lines: &[String]) -> String {
    let lines: Vec<_> = lines
        .iter()
        .map(|line| crate::display::single_line(line))
        .collect();
    lines.join("\n")
}

pub fn update_check() -> io::Result<String> {
    let m = manifest()?;
    let latest = latest_release(&m)?;
    let current = env!("CARGO_PKG_VERSION");
    if compare_versions(&latest, current).is_some_and(|order| order.is_gt()) {
        return Ok(format!(
            "Update available: dshrs {latest} (current {current}). Run `dshrs update` to install it."
        ));
    }
    Ok(format!("dshrs {current} is the latest release."))
}

pub fn set_model(model: &str) -> io::Result<()> {
    let (provider, route) = model
        .split_once('/')
        .filter(|(provider, route)| !provider.is_empty() && !route.is_empty())
        .ok_or_else(|| {
            io::Error::other("Enter a provider/model route such as openai-codex/gpt-5.")
        })?;
    if provider.contains(char::is_whitespace) || route.contains(char::is_whitespace) {
        return Err(io::Error::other(
            "Provider/model route cannot contain whitespace.",
        ));
    }
    let mut changes = serde_json::Map::new();
    changes.insert("model".into(), model.into());
    save_config(changes)
}

pub fn configured_model() -> io::Result<Option<String>> {
    Ok(config()?["model"].as_str().map(str::to_owned))
}

/// The saved default model and display preferences; null when none are saved.
pub fn config() -> io::Result<Value> {
    read_json(&state_dir()?.join("config.json"))
}

/// Replaces only the given keys, so a preference never drops the model and
/// two running frontends keep each other's changes.
pub fn save_config(changes: serde_json::Map<String, Value>) -> io::Result<()> {
    merge_json(&state_dir()?.join("config.json"), changes)
}

fn read_json(path: &Path) -> io::Result<Value> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Value::Null),
        Err(error) => Err(error),
    }
}

fn merge_json(path: &Path, changes: serde_json::Map<String, Value>) -> io::Result<()> {
    let mut merged = match read_json(path)? {
        Value::Object(object) => object,
        Value::Null => serde_json::Map::new(),
        _ => {
            return Err(io::Error::other(format!(
                "{} is not a JSON object",
                path.display()
            )));
        }
    };
    merged.extend(changes);
    atomic_json(path, &Value::Object(merged))
}

/// Directories whose last session is remembered for `--continue`.
const LAST_SESSIONS: usize = 200;

/// The session last used in `cwd` and when, in Unix milliseconds. Harness
/// records when a session was created but not when it was last used.
pub fn last_session(cwd: &str) -> io::Result<Option<(String, u64)>> {
    let all = read_json(&state_dir()?.join("last-sessions.json"))?;
    let entry = &all[cwd];
    Ok(entry["session"]
        .as_str()
        .zip(entry["at"].as_u64())
        .map(|(session, at)| (session.to_owned(), at)))
}

pub fn remember_session(cwd: &str, session: &str) -> io::Result<()> {
    let path = state_dir()?.join("last-sessions.json");
    // Only a convenience pointer: start over if it cannot be read.
    let mut all = match read_json(&path) {
        Ok(Value::Object(all)) => all,
        _ => serde_json::Map::new(),
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis() as u64;
    all.insert(
        cwd.to_owned(),
        serde_json::json!({"session": session, "at": now}),
    );
    while all.len() > LAST_SESSIONS {
        let Some(oldest) = all
            .iter()
            .min_by_key(|(_, entry)| entry["at"].as_u64().unwrap_or(0))
            .map(|(cwd, _)| cwd.clone())
        else {
            break;
        };
        all.remove(&oldest);
    }
    atomic_json(&path, &Value::Object(all))
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

fn atomic_json(path: &Path, value: &Value) -> io::Result<()> {
    let temp = stage_json(path, value)?;
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// Writes `value` beside `path`, ready to be renamed over it.
fn stage_json(path: &Path, value: &Value) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing state directory."))?;
    private_dir(parent)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let temp = parent.join(format!(".selection-{}-{stamp}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    use std::io::Write;
    let written = serde_json::to_writer(&mut file, value)
        .map_err(io::Error::other)
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all());
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

fn frontend_dir(version: &str) -> io::Result<PathBuf> {
    let _validated = runtime_dir(version)?;
    Ok(root()?.join("versions").join(version))
}

fn current_frontend() -> io::Result<Option<String>> {
    current_frontend_at(&root()?)
}

fn current_frontend_at(root: &Path) -> io::Result<Option<String>> {
    let link = root.join("current");
    let target = match fs::read_link(&link) {
        Ok(target) => target,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some(version) = target.file_name().and_then(|name| name.to_str()) else {
        return Err(io::Error::other("Invalid frontend current symlink."));
    };
    if target.parent() != Some(root.join("versions").as_path()) {
        return Err(io::Error::other(
            "Frontend selection points outside the managed versions directory.",
        ));
    }
    Ok(Some(version.to_owned()))
}

/// Points the launcher at `version` and records `previous` for rollback. On
/// failure both stay as they were, unless switching the launcher back fails
/// too: `version` then stays selected with the old record, and the error says so.
fn select_frontend(version: &str, previous: &str) -> io::Result<()> {
    let record = state_dir()?.join("frontend-selection.json");
    select_frontend_at(&root()?, &record, version, previous, |from, to| {
        fs::rename(from, to)
    })
}

/// Everything that needs disk space, the way back included, is prepared before
/// the launcher changes. Only renames follow.
fn select_frontend_at(
    root: &Path,
    record: &Path,
    version: &str,
    previous: &str,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::unix::fs::symlink;
    let _validated = runtime_dir(version)?;
    let target = root.join("versions").join(version);
    if !target.join("dshrs").is_file() {
        return Err(io::Error::other(format!(
            "Frontend version {version} is not installed."
        )));
    }
    let current = root.join("current");
    let before = fs::read_link(&current)?;
    let staged = root.join(format!(
        ".select-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
    ));
    fs::create_dir(&staged)?;
    let (next, back) = (staged.join("next"), staged.join("back"));
    let value = serde_json::json!({"active": version, "previous": previous});
    let outcome = symlink(&target, &next)
        .and_then(|()| symlink(&before, &back))
        .and_then(|()| stage_json(record, &value))
        .and_then(|staged_record| {
            let switched = rename(&next, &current).and_then(|()| {
                rename(&staged_record, record).map_err(|error| match rename(&back, &current) {
                    Ok(()) => error,
                    Err(restore) => io::Error::other(format!(
                        "Could not save the rollback record ({error}) or switch back ({restore}). The launcher now runs dshrs {version}; dshrs {previous} is still installed at {}.",
                        before.display()
                    )),
                })
            });
            let _ = fs::remove_file(&staged_record);
            switched
        });
    let _ = fs::remove_dir_all(&staged);
    outcome
}

fn asset_checksum(stage: &Path, archive: &str) -> io::Result<()> {
    let available = Command::new("shasum")
        .args(["-a", "256", "/dev/null"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    let checksum_file = format!("{archive}.sha256");
    let mut command = if available {
        let mut command = Command::new("shasum");
        command.args(["-a", "256", "-c"]);
        command
    } else {
        let mut command = Command::new("sha256sum");
        command.arg("-c");
        command
    };
    let status = command.current_dir(stage).arg(checksum_file).status()?;
    if !status.success() {
        return Err(io::Error::other(
            "Release archive SHA-256 verification failed.",
        ));
    }
    Ok(())
}

/// Accepts only regular files at the top level, so nothing can be extracted
/// elsewhere. Extra files are allowed: a later release may add some.
fn validate_release_archive(archive: &Path) -> io::Result<()> {
    let list = |flag: &str| -> io::Result<String> {
        let output = Command::new("tar").arg(flag).arg(archive).output()?;
        if !output.status.success() {
            return Err(io::Error::other(
                "Downloaded release archive is not a readable tar.gz.",
            ));
        }
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let names = list("-tzf")?;
    let mut entries: Vec<_> = names.lines().collect();
    entries.sort_unstable();
    let plain = |name: &&str| {
        !name.starts_with(['.', '-'])
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    if !entries.iter().all(plain)
        || entries.windows(2).any(|pair| pair[0] == pair[1])
        || !["compatibility.json", "dshrs"]
            .iter()
            .all(|name| entries.contains(name))
    {
        return Err(io::Error::other("Unexpected paths in release archive."));
    }
    // tar's verbose listing begins each member with its file type.
    let verbose = list("-tvzf")?;
    if verbose.lines().count() != entries.len()
        || !verbose.lines().all(|line| line.starts_with('-'))
    {
        return Err(io::Error::other(
            "Release archive contains a non-regular file.",
        ));
    }
    Ok(())
}

pub fn update_frontend() -> io::Result<String> {
    let _lock = operation_lock()?;
    let current = env!("CARGO_PKG_VERSION");
    let m = manifest()?;
    let latest = latest_release(&m)?;
    if !compare_versions(&latest, current).is_some_and(|order| order.is_gt()) {
        return Ok(format!("dshrs {current} is already the latest release."));
    }
    let previous = current_frontend()?.ok_or_else(|| io::Error::other("This binary is not installed in the managed versions layout. Install with scripts/install.sh before updating."))?;
    if previous != current {
        return Err(io::Error::other(format!(
            "Running binary version {current} does not match selected install {previous}; relaunch from the managed launcher and retry."
        )));
    }
    // Desktop brings its own Harness and updates it.
    let desktop = crate::desktop::selected()?.is_some();

    let root = root()?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let stage = root.join(format!(".update-stage-{}-{stamp}", std::process::id()));
    private_dir(&root.join("versions"))?;
    private_dir(&stage)?;
    let outcome = (|| {
        let target = current_platform();
        let archive = format!("dshrs-{latest}-{target}.tar.gz");
        download_release(&m.github_repository, &latest, &archive, &stage)?;
        asset_checksum(&stage, &archive)?;
        validate_release_archive(&stage.join(&archive))?;
        let extracted = stage.join("unpacked");
        fs::create_dir(&extracted)?;
        let unpack = Command::new("tar")
            .args(["-xzf"])
            .arg(stage.join(&archive))
            .arg("-C")
            .arg(&extracted)
            .status()?;
        if !unpack.success() {
            return Err(io::Error::other(
                "Could not extract verified release archive.",
            ));
        }
        let candidate_text = fs::read_to_string(extracted.join("compatibility.json"))?;
        let candidate = parse_manifest(&candidate_text)?;
        if candidate.frontend_version != latest || !installable(&candidate, &m, current_platform())
        {
            return Err(io::Error::other(
                "The release does not support this platform or is not a dshrs release.",
            ));
        }
        if !runs_as(&extracted.join("dshrs"), &latest) {
            return Err(io::Error::other(
                "Staged frontend binary failed its version check.",
            ));
        }
        // Before anything switches: a failure here leaves this version in use.
        if !desktop {
            println!("{}", provision(&candidate)?);
        }
        // After a rollback this version is on disk already, but nothing vouches
        // for that copy any more: the one just verified takes its place.
        let installed = frontend_dir(&latest)?;
        let replaced = stage.join("replaced");
        let had_copy = fs::symlink_metadata(&installed).is_ok();
        if had_copy {
            fs::rename(&installed, &replaced)?;
        }
        if let Err(error) = fs::rename(&extracted, &installed) {
            if had_copy {
                let _ = fs::rename(&replaced, &installed);
            }
            return Err(error);
        }
        select_frontend(&latest, &previous)?;
        Ok(format!(
            "Updated dshrs {current} → {latest}. Open sessions keep running {previous}; `dshrs rollback` returns to it."
        ))
    })();
    // Leftovers are harmless and must not hide the outcome.
    let _ = fs::remove_dir_all(&stage);
    outcome
}

/// Whether `binary` runs here and reports `version`.
fn runs_as(binary: &Path, version: &str) -> bool {
    Command::new(binary)
        .arg("--version")
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).trim() == format!("dshrs {version}")
        })
}

pub fn rollback_frontend() -> io::Result<String> {
    let _lock = operation_lock()?;
    let path = state_dir()?.join("frontend-selection.json");
    let state = read_json(&path)?;
    let previous = state["previous"]
        .as_str()
        .ok_or_else(|| io::Error::other("No previous dshrs version to roll back to."))?;
    if !runs_as(&frontend_dir(previous)?.join("dshrs"), previous) {
        return Err(io::Error::other(format!(
            "The installed copy of dshrs {previous} is missing or damaged. Nothing was changed; `dshrs update` installs the latest release."
        )));
    }
    let active = current_frontend()?
        .ok_or_else(|| io::Error::other("Managed frontend selection is missing."))?;
    select_frontend(previous, &active)?;
    Ok(format!(
        "Rolled back to dshrs {previous}. Running sessions were not modified."
    ))
}

fn operation_lock() -> io::Result<File> {
    let dir = state_dir()?;
    private_dir(&dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("update.lock"))?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => {
            io::Error::other("Another dshrs update/setup operation is already running.")
        }
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

pub fn setup() -> io::Result<String> {
    let _lock = operation_lock()?;
    provision(&manifest()?)
}

/// Installs the Harness version `m` pins, beside any others. The caller holds
/// the operation lock.
fn provision(m: &Manifest) -> io::Result<String> {
    if !m
        .supported_platforms
        .iter()
        .any(|p| p == current_platform())
    {
        return Err(io::Error::other(format!(
            "Unsupported platform {}. Supported: {}",
            current_platform(),
            m.supported_platforms.join(", ")
        )));
    }
    let node = node_version().ok_or_else(|| io::Error::other(format!("Node.js ({}) and npm are required to install DeepSeek Harness {}. Install them, or on a Mac the DeepSeek Harness desktop app (https://www.deepseek.com/en/download/), then retry.", m.node_requirement, m.harness_version)))?;
    if !node_satisfies(&node, &m.node_requirement) {
        return Err(io::Error::other(format!(
            "DeepSeek Harness {} needs Node.js {}, but this is {node}. Install a supported Node.js release and retry.",
            m.harness_version, m.node_requirement
        )));
    }
    let npm = Command::new("npm")
        .arg("--version")
        .stdout(Stdio::null())
        .status()?;
    if !npm.success() {
        return Err(io::Error::other(
            "npm is required to provision the pinned Harness runtime.",
        ));
    }
    let target = runtime_dir(&m.harness_version)?;
    let installed_dsh = target.join("node_modules/.bin/dsh");
    if installed_dsh.is_file() {
        let probe = Command::new(&installed_dsh).arg("--version").output()?;
        if !probe.status.success()
            || String::from_utf8_lossy(&probe.stdout).trim() != m.harness_version
        {
            return Err(io::Error::other(format!(
                "Existing managed Harness at {} failed the pinned version check; it was left untouched.",
                target.display()
            )));
        }
        return Ok(format!(
            "Harness {} is already installed at {}.",
            m.harness_version,
            target.display()
        ));
    }
    if target.exists() {
        return Err(io::Error::other(format!(
            "An incomplete managed Harness directory exists at {}; it was preserved. Inspect or move it aside before setup.",
            target.display()
        )));
    }
    let parent = target.parent().unwrap();
    private_dir(parent)?;
    private_dir(&root()?.join("harness-home"))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let stage = parent.join(format!(".harness-stage-{}-{stamp}", std::process::id()));
    private_dir(&stage)?;
    let result = (|| {
        let package = format!("{}@{}", m.harness_package, m.harness_version);
        let status = Command::new("npm")
            .args(["install", "--prefix"])
            .arg(&stage)
            .args(["--no-audit", "--no-fund", "--save-exact", &package])
            .status()?;
        if !status.success() {
            return Err(io::Error::other(
                "npm could not install the pinned Harness package; staged files were discarded.",
            ));
        }
        // npm can hoist a floating peer range to the root while nesting dozens
        // of exact runtime copies beneath @deepseek-ai packages. Deduplicating
        // keeps compatible exact copies at one root package, removing
        // hundreds of duplicate module files from every Harness startup.
        let dedupe = Command::new("npm")
            .args(["dedupe", "--prefix"])
            .arg(&stage)
            .args(["--no-audit", "--no-fund", "--ignore-scripts"])
            .status()?;
        if !dedupe.success() {
            return Err(io::Error::other(
                "npm could not deduplicate the pinned Harness dependency tree; staged files were discarded.",
            ));
        }
        let binary = stage.join("node_modules/.bin/dsh");
        let probe = Command::new(&binary)
            .arg("--version")
            .env("DSH_HOME", root()?.join("harness-home"))
            .output()?;
        if !probe.status.success()
            || String::from_utf8_lossy(&probe.stdout).trim() != m.harness_version
        {
            return Err(io::Error::other(format!(
                "Staged Harness failed version verification (expected {}).",
                m.harness_version
            )));
        }
        fs::rename(&stage, &target)?;
        Ok(())
    })();
    if stage.exists() {
        let _ = fs::remove_dir_all(&stage);
    }
    result?;
    Ok(format!(
        "Installed verified Harness {}. User sessions remain in {}.",
        m.harness_version,
        root()?.join("harness-home").display()
    ))
}

#[cfg(test)]
mod tests;
