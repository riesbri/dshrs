//! The Harness runtime bundled with the official DeepSeek Harness Desktop app.
//!
//! Desktop ships the exact `dsh` CLI it was built with and needs no Node.js or
//! npm. Launching that CLI with the `sdk` profile over the default Harness home
//! shares sessions, credentials and workspaces with the app. The app's own
//! `desktop` profile cannot be booted from outside it (docs/adr/0017).
use serde_json::Value;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// `auto` (default), `desktop` or `managed`.
pub const CHOICE_ENV: &str = "DSHRS_HARNESS";
/// Where the app is, when it is not in an Applications folder.
pub const APP_ENV: &str = "DSHRS_DESKTOP_APP";
const BUNDLE: &str = "DeepSeek Harness.app";
const SHARE: &str = include_str!("bridge/share-providers.cjs");

#[derive(Clone, Debug, PartialEq)]
pub struct Desktop {
    pub app: PathBuf,
    /// Desktop and its bundled dsh always carry the same version.
    pub version: String,
}

/// What preparing the shared home did.
#[derive(Debug, PartialEq)]
pub struct Shared {
    /// This call created the shared provider row.
    pub created: bool,
    pub providers: Vec<String>,
    /// The default model Desktop starts new sessions with.
    pub route: Option<String>,
}

/// The app this launch should use, or `None` for the managed runtime.
pub fn selected() -> io::Result<Option<Desktop>> {
    let choice = env::var(CHOICE_ENV).unwrap_or_default();
    match choice.as_str() {
        "managed" => Ok(None),
        "" | "auto" => Ok(find()),
        "desktop" => find().map(Some).ok_or_else(|| {
            io::Error::other(format!(
                "{CHOICE_ENV}=desktop, but DeepSeek Harness Desktop was not found. Install it, or set {APP_ENV} to the app."
            ))
        }),
        other => Err(io::Error::other(format!(
            "{CHOICE_ENV} must be auto, desktop or managed, not {other:?}."
        ))),
    }
}

fn find() -> Option<Desktop> {
    if let Some(app) = env::var_os(APP_ENV).filter(|app| !app.is_empty()) {
        return Desktop::at(Path::new(&app));
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let user = env::var_os("HOME").map(|home| PathBuf::from(home).join("Applications"));
    [Some(PathBuf::from("/Applications")), user]
        .into_iter()
        .flatten()
        .find_map(|dir| Desktop::at(&dir.join(BUNDLE)))
}

impl Desktop {
    pub fn at(app: &Path) -> Option<Self> {
        let info = fs::read_to_string(app.join("Contents/Info.plist")).ok()?;
        let found = Self {
            app: app.into(),
            version: plist_string(&info, "CFBundleShortVersionString")?,
        };
        (found.dsh().is_file() && found.executable().is_file()).then_some(found)
    }

    pub fn dsh(&self) -> PathBuf {
        self.app.join("Contents/Resources/runtime/cli/bin/dsh")
    }

    /// The entry module `dsh()` runs, inside the app's archive.
    pub fn cli(&self) -> PathBuf {
        self.app.join(
            "Contents/Resources/app.asar/dsh/node_modules/@deepseek-ai/dsh-desktop-host/lib/cli.js",
        )
    }

    /// Runs as Node.js when `ELECTRON_RUN_AS_NODE` is set.
    pub fn executable(&self) -> PathBuf {
        self.app.join("Contents/MacOS/DeepSeek Harness")
    }

    /// The app updates itself, so it can move past the version this build was
    /// tested with. That is worth saying, not worth refusing to start.
    pub fn mismatch(&self, tested: &str) -> Option<String> {
        (self.version != tested).then(|| {
            format!(
                "DeepSeek Harness Desktop is {}, but this dshrs was tested with {tested}. If something misbehaves, update dshrs or start it with {CHOICE_ENV}=managed.",
                self.version
            )
        })
    }

    /// Creates the home-level provider row that every profile reads, unless one
    /// exists, and reports the default model. See share-providers.cjs.
    pub fn share(&self, home: &Path) -> io::Result<Shared> {
        let output = Command::new(self.executable())
            .args(["-e", SHARE, "--"])
            .arg(self.cli())
            .arg(home)
            .env("ELECTRON_RUN_AS_NODE", "1")
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::other(format!(
                "Could not share model providers with Desktop: {}",
                detail.trim().lines().last().unwrap_or("no detail")
            )));
        }
        let value: Value = serde_json::from_slice(&output.stdout).map_err(io::Error::other)?;
        Ok(Shared {
            created: value["shared"].as_bool().unwrap_or(false),
            providers: value["providers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            route: value["route"].as_str().map(str::to_owned),
        })
    }
}

/// The home Harness itself would use: `DSH_HOME`, else `~/.dsh`.
pub fn default_home() -> io::Result<PathBuf> {
    env::var_os("DSH_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".dsh")))
        .ok_or_else(|| io::Error::other("HOME is not set."))
}

/// A cheap check that keeps ordinary launches from starting the helper.
pub fn is_shared(home: &Path) -> bool {
    fs::read_to_string(home.join("cordis.patch.yml")).is_ok_and(|text| {
        text.lines()
            .any(|line| !line.trim_start().starts_with('#') && line.contains("llm-pi-ai"))
    })
}

/// Whether the managed runtime's own home holds sessions Desktop does not show.
pub fn has_sessions(managed_home: &Path) -> bool {
    fs::read_dir(managed_home.join("sessions")).is_ok_and(|mut dir| dir.next().is_some())
}

/// Said once, on the first launch that moves someone from the managed home to
/// Desktop's. `marker` remembers it; failing to write that only repeats it.
pub fn switch_notice(managed_home: &Path, marker: &Path) -> Option<String> {
    if marker.exists() || !has_sessions(managed_home) {
        return None;
    }
    if let Some(dir) = marker.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(marker, "");
    Some(format!(
        "dshrs now uses DeepSeek Harness Desktop and its sessions. Your earlier dshrs sessions are kept but not listed here; to open them, start dshrs with {CHOICE_ENV}=managed."
    ))
}

/// Reads one string from an XML property list, the form electron-builder writes.
fn plist_string(text: &str, key: &str) -> Option<String> {
    let (_, rest) = text.split_once(&format!("<key>{key}</key>"))?;
    let (value, _) = rest
        .trim_start()
        .strip_prefix("<string>")?
        .split_once("</string>")?;
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLIST: &str = "<dict>\n<key>CFBundleName</key>\n<string>x</string>\n\
        <key>CFBundleShortVersionString</key>\n    <string>0.3.0-rc.5</string>\n</dict>";

    fn scratch(label: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("dshrs-desktop-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn plist_version_is_read_only_from_its_own_key() {
        assert_eq!(
            plist_string(PLIST, "CFBundleShortVersionString").as_deref(),
            Some("0.3.0-rc.5")
        );
        assert_eq!(plist_string(PLIST, "Missing"), None);
        assert_eq!(
            plist_string("<key>K</key><true/><string>no</string>", "K"),
            None
        );
    }

    #[test]
    fn an_app_needs_its_version_cli_and_executable() {
        let app = scratch("app");
        assert_eq!(Desktop::at(&app), None);
        for file in [
            "Contents/Info.plist",
            "Contents/MacOS/DeepSeek Harness",
            "Contents/Resources/runtime/cli/bin/dsh",
        ] {
            assert_eq!(Desktop::at(&app), None, "incomplete before {file}");
            let path = app.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, PLIST).unwrap();
        }
        let found = Desktop::at(&app).unwrap();
        assert_eq!(found.version, "0.3.0-rc.5");
        assert_eq!(found.mismatch("0.3.0-rc.5"), None);
        let warning = found.mismatch("0.3.0").unwrap();
        assert!(warning.contains("0.3.0-rc.5") && warning.contains(CHOICE_ENV));
        fs::remove_dir_all(app).unwrap();
    }

    #[test]
    fn the_switch_from_managed_sessions_is_announced_once() {
        let root = scratch("switch");
        let (home, marker) = (root.join("harness-home"), root.join("state/noticed"));
        assert_eq!(switch_notice(&home, &marker), None);
        fs::create_dir_all(home.join("sessions")).unwrap();
        assert_eq!(switch_notice(&home, &marker), None, "no earlier sessions");
        assert!(!marker.exists());
        fs::create_dir(home.join("sessions/project")).unwrap();
        let notice = switch_notice(&home, &marker).unwrap();
        assert!(notice.contains("DSHRS_HARNESS=managed"), "{notice}");
        assert_eq!(switch_notice(&home, &marker), None, "only once");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_an_active_row_counts_as_shared() {
        let home = scratch("home");
        assert!(!is_shared(&home));
        fs::write(home.join("cordis.patch.yml"), "# - id: llm-pi-ai\n[]\n").unwrap();
        assert!(!is_shared(&home));
        fs::write(home.join("cordis.patch.yml"), "- id: llm-pi-ai\n").unwrap();
        assert!(is_shared(&home));
        fs::remove_dir_all(home).unwrap();
    }
}
