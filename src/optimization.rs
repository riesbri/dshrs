//! The native frontend profile: Harness's official `sdk` profile plus a small
//! embedded optimization overlay.
//!
//! Harness has no profile inheritance and keeps provider routes and editable
//! settings in the profile's own `cordis.patch.yml`. A separate profile would
//! lose them, and a `--patch` row `config` override replaces the whole row and
//! blocks Harness's settings editor. This overlay therefore only carries safe,
//! row-level switches and is passed ahead of user patches and the bridge patch.
use crate::catalog::overlay::{PLUGIN, Selected};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// The official Harness profile the native frontend launches.
pub const PROFILE: &str = "sdk";
/// The embedded overlay shipped with this frontend.
pub const PATCH: &str = include_str!("sdk-optimizations.patch.yml");
/// Short non-mutating description for `dshrs doctor`.
pub const DESCRIPTION: &str =
    "native frontend profile: official sdk profile + embedded optimization overlay";

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// A private temporary copy of the embedded overlay, removed on drop.
pub struct Optimization {
    dir: PathBuf,
    patch: PathBuf,
}

impl Optimization {
    /// Materializes the overlay for the official SDK profile. Other profiles
    /// are launched unchanged. `catalog` adds newer model data to the same
    /// patch (docs/adr/0018). The returned file is fully written before the
    /// caller passes its path to Harness.
    pub fn prepare(profile: &str, catalog: Option<&Selected>) -> io::Result<Option<Self>> {
        if profile != PROFILE {
            return Ok(None);
        }
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let sequence = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!(
            "dshrs-sdk-profile-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let prepared = (|| {
            let patch = dir.join("sdk-optimizations.yml");
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&patch)?;
            file.write_all(PATCH.as_bytes())?;
            if let Some(catalog) = catalog {
                let plugin = dir.join("dshrs-catalog.mjs");
                fs::write(&plugin, PLUGIN)?;
                write!(file, "\n{}", catalog.rows(&plugin))?;
            }
            file.flush()?;
            Ok(Self {
                dir: dir.clone(),
                patch,
            })
        })();
        match prepared {
            Ok(overlay) => Ok(Some(overlay)),
            Err(error) => {
                let _ = fs::remove_dir_all(&dir);
                Err(error)
            }
        }
    }

    pub fn patch(&self) -> &Path {
        &self.patch
    }
}

impl Drop for Optimization {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn overlay_is_private_complete_and_removed_on_drop() {
        let overlay = Optimization::prepare(PROFILE, None).unwrap().unwrap();
        let patch = overlay.patch().to_path_buf();
        assert_eq!(fs::read_to_string(&patch).unwrap(), PATCH);
        assert_eq!(
            fs::metadata(patch.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&patch).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let dir = patch.parent().unwrap().to_path_buf();
        drop(overlay);
        assert!(!dir.exists());
    }

    #[test]
    fn other_profiles_are_launched_unchanged() {
        assert!(Optimization::prepare("web", None).unwrap().is_none());
        assert!(
            Optimization::prepare("sdk-minimal", None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn overlay_only_switches_unused_rows_and_extend_title_fallback() {
        for row in [
            "typert-loader",
            "typert",
            "typert-gateway",
            "remote-access",
            "otel",
            "session-telemetry-otel",
            "workspace",
            "session-projection-cache",
            "connection",
            "file-upload",
            "action-cards",
            "creation-recommendations",
            "plugin-recommendations",
        ] {
            assert!(PATCH.contains(&format!("- id: {row}")));
        }
        assert_eq!(PATCH.matches("disabled: true").count(), 13);
        // A config override outranks the profile layer and replaces the whole
        // row config, breaking editable provider/settings rows. The title
        // fallback row is the sole exception: it is not settings-owned, and
        // its complete schema config is repeated here.
        assert_eq!(PATCH.matches("config:").count(), 1);
        assert!(PATCH.contains(
            "- id: session-title\n  config:\n    fallbackMaxWords: 12\n    fallbackMaxBytes: 80\n    maxTitleBytes: 80"
        ));
        assert!(!PATCH.contains("llm-deepseek"));
        assert!(!PATCH.contains("plugin-manager"));
        assert!(!PATCH.contains("schedule"));
    }
}
