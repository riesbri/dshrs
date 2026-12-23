//! Newer model data for a Harness whose packages dshrs must not change:
//! Desktop's bundled CLI and npm installs (docs/adr/0018).
//!
//! An update downloads the newest compatible Pi AI, keeps only its model data,
//! and the next launch loads it through an embedded Harness plugin
//! (src/bridge/dshrs-catalog.mjs), which decides what is safe to take.
use super::*;
use crate::{desktop::Desktop, managed};
use base64::Engine;

/// The embedded Harness plugin that merges a catalog into Pi AI.
pub const PLUGIN: &str = include_str!("../bridge/dshrs-catalog.mjs");
const CATALOG: &str = "catalog.json";
const REGISTRY: &str = "https://registry.npmjs.org/";
const DATA: &str = "package/dist/providers/data";
const CALL: &str = r#"
const [plugin, method, input] = process.argv.slice(-3);
import(require('node:url').pathToFileURL(plugin))
    .then(module => module[method](JSON.parse(input)))
    .then(value => console.log(JSON.stringify(value)))
    .catch(error => { console.error(error.message); process.exitCode = 1; });
"#;

/// A downloaded catalog and the Harness it is for, as the plugin's config.
#[derive(Clone, Debug, PartialEq)]
pub struct Selected {
    anchor: PathBuf,
    file: PathBuf,
}

impl Selected {
    pub fn new(anchor: PathBuf, file: PathBuf) -> Self {
        Self { anchor, file }
    }

    /// The files it stands for: the Harness it is for and the catalog.
    pub fn paths(&self) -> [&Path; 2] {
        [&self.anchor, &self.file]
    }

    /// Patch rows that load the plugin at `plugin` and make the adapter wait
    /// for it. JSON is YAML, so paths need no further quoting.
    pub fn rows(&self, plugin: &Path) -> String {
        format!(
            "- insert:\n    - id: dshrs-catalog\n      name: {}\n      config: {}\n- id: llm-pi-ai\n  inject: [dshrsCatalog]\n",
            json!(plugin),
            json!({ "anchor": self.anchor, "file": self.file }),
        )
    }
}

pub struct Overlay {
    /// Runs the plugin outside a session, on the Node.js Harness itself uses.
    node: PathBuf,
    /// A file inside the install, from which its packages resolve.
    anchor: PathBuf,
    store: Store,
}

impl Overlay {
    /// State is kept per Harness version, so an update of Harness, which brings
    /// its own Pi AI, starts from its bundled models again.
    pub fn find(executable: &str) -> io::Result<Option<Self>> {
        let Some(dsh) = on_path(executable).and_then(|path| path.canonicalize().ok()) else {
            return Ok(None);
        };
        let desktop = dsh
            .ancestors()
            .nth(6)
            .and_then(Desktop::at)
            .filter(|desktop| desktop.dsh() == dsh);
        let (node, anchor, kind, version) = if let Some(desktop) = desktop {
            let (node, anchor) = (desktop.executable(), desktop.cli());
            (node, anchor, "desktop", desktop.version)
        } else if dsh.ends_with("@deepseek-ai/dsh/lib/bin.js") {
            let anchor = dsh.ancestors().nth(2).unwrap().join(MANIFEST);
            let manifest: Value = serde_json::from_slice(&fs::read(&anchor)?)?;
            let version = required(&manifest, "version")?.to_owned();
            ("node".into(), anchor, "npm", version)
        } else {
            return Ok(None);
        };
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b".-+".contains(&byte);
        if !version.bytes().all(plain) {
            return Ok(None);
        }
        let state = managed::root()?
            .join("catalog")
            .join(format!("{kind}-{version}"));
        Ok(Some(Self {
            node,
            anchor,
            store: Store(state),
        }))
    }

    /// What the next launch should load, if anything.
    pub fn selected(&self) -> io::Result<Option<Selected>> {
        let state = self.store.selection()?;
        Ok(self.generation(&state["active"]).map(|dir| Selected {
            anchor: self.anchor.clone(),
            file: dir.join(CATALOG),
        }))
    }

    fn generation(&self, id: &Value) -> Option<PathBuf> {
        self.store
            .generation(id)
            .filter(|dir| dir.join(CATALOG).is_file())
    }

    pub(super) fn change(&self, rollback: bool, canceled: &AtomicBool) -> io::Result<String> {
        let _lock = self.store.lock()?;
        let state = self.store.selection()?;
        let active = self.generation(&state["active"]);
        let stage = self.store.stage()?;
        if rollback {
            if active.is_none() {
                return Ok("No catalog update to roll back.".into());
            }
            let prior = self
                .generation(&state["previous"])
                .map_or(Value::Null, |_| state["previous"].clone());
            self.store.select(&stage.0, prior, Value::Null, canceled)?;
            return Ok(
                "Catalog rolled back for the next launch. If your start model came from the update, start with --model PROVIDER/MODEL to use another."
                    .into(),
            );
        }

        let installed = self.call(&stage.0, "probe", &json!(self.anchor), canceled)?;
        let base = required(&installed, "catalog")?;
        // An update prepared for another Pi AI is not applied, so it is not current.
        let current = active
            .and_then(|dir| fs::read(dir.join(CATALOG)).ok())
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
            .filter(|catalog| catalog["base"] == base);
        let current = current
            .as_ref()
            .and_then(|catalog| catalog["version"].as_str());
        let version = current.unwrap_or(base);
        let release = self.newest(&stage.0, required(&installed, "range")?, canceled)?;
        if stable(&release.version) <= stable(version) {
            return Ok(format!(
                "Pi AI {version} is already up to date for this Harness."
            ));
        }

        let providers = self.download(&stage.0, &release, &installed["schema"], canceled)?;
        let file = stage.0.join(CATALOG);
        fs::write(
            &file,
            serde_json::to_vec(&json!({
                "version": release.version, "base": base, "providers": providers,
            }))?,
        )?;
        // The same merge the next launch does, on the same Pi AI.
        let merged = self.call(
            &stage.0,
            "overlay",
            &json!({ "anchor": self.anchor, "file": file }),
            canceled,
        )?;
        let id = stage.0.file_name().and_then(|name| name.to_str()).unwrap();
        let previous = current.map_or(Value::Null, |_| state["active"].clone());
        self.store
            .select(&stage.0, json!(id), previous.clone(), canceled)?;
        self.prune(&[json!(id), previous]);
        let message = format!(
            "Pi AI models {version} → {}: {} added, {} corrected compared with this Harness. Restart dshrs to use them.",
            release.version, merged["added"], merged["corrected"]
        );
        stage.keep();
        Ok(message)
    }

    /// Runs one of the plugin's functions on Harness's own Node.js.
    fn call(
        &self,
        stage: &Path,
        method: &str,
        input: &Value,
        canceled: &AtomicBool,
    ) -> io::Result<Value> {
        let plugin = stage.join("dshrs-catalog.mjs");
        fs::write(&plugin, PLUGIN)?;
        let mut command = Command::new(&self.node);
        command
            .args(["-e", CALL, "--"])
            .arg(&plugin)
            .args([method, &input.to_string()])
            .env("ELECTRON_RUN_AS_NODE", "1")
            .current_dir(stage);
        let output = execute(command, stage, canceled)?;
        fs::remove_file(plugin)?;
        Ok(serde_json::from_slice(&output)?)
    }

    fn newest(&self, stage: &Path, range: &str, canceled: &AtomicBool) -> io::Result<Release> {
        let mut command = managed::curl();
        command
            .args(["-H", "Accept: application/vnd.npm.install-v1+json"])
            .arg(format!("{REGISTRY}{PI}"));
        let listing: Value = serde_json::from_slice(&execute(command, stage, canceled)?)?;
        select_release(&listing, range)
    }

    /// Downloads and verifies `release`; returns its chat models by provider.
    fn download(
        &self,
        stage: &Path,
        release: &Release,
        schema: &Value,
        canceled: &AtomicBool,
    ) -> io::Result<Value> {
        let archive = stage.join("pi-ai.tgz");
        let mut command = managed::curl();
        command
            .args(["--max-filesize", "33554432", "-o"])
            .arg(&archive)
            .arg(&release.tarball);
        execute(command, stage, canceled)?;
        let (program, args): (_, &[&str]) = if cfg!(target_os = "macos") {
            ("shasum", &["-a", "512", "pi-ai.tgz"])
        } else {
            ("sha512sum", &["pi-ai.tgz"])
        };
        let digest = run(stage, stage, program, args, canceled)?;
        let digest = String::from_utf8_lossy(&digest);
        if digest.split_whitespace().next() != Some(release.sha512.as_str()) {
            return Err(io::Error::other(
                "The downloaded Pi AI package failed its checksum.",
            ));
        }
        run(stage, stage, "tar", &["-xzf", "pi-ai.tgz", DATA], canceled)?;
        let data = stage.join(DATA);
        let manifest: Value = serde_json::from_slice(&fs::read(data.join(".manifest.json"))?)?;
        if !schema.is_number() || manifest["schemaVersion"] != *schema {
            return Err(io::Error::other(format!(
                "Pi AI {} stores its models in a format this Harness does not know. Update Harness instead.",
                release.version
            )));
        }
        let mut providers = serde_json::Map::new();
        for entry in fs::read_dir(&data)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(provider) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            if provider.starts_with('.') || !entry.file_type()?.is_file() {
                continue;
            }
            let groups: Value = serde_json::from_slice(&fs::read(entry.path())?)?;
            let models = groups
                .as_object()
                .into_iter()
                .flat_map(|groups| groups.values())
                .filter_map(Value::as_object)
                .flat_map(|models| models.values())
                .filter(|model| model["type"] == "chat")
                .cloned()
                .collect();
            providers.insert(provider.to_owned(), Value::Array(models));
        }
        fs::remove_dir_all(stage.join("package"))?;
        fs::remove_file(archive)?;
        Ok(Value::Object(providers))
    }

    /// Drops generations that can no longer be selected. Best effort: a
    /// leftover only takes space.
    fn prune(&self, keep: &[Value]) {
        for entry in fs::read_dir(&self.store.0).into_iter().flatten().flatten() {
            let id = json!(entry.file_name().to_string_lossy());
            if !keep.contains(&id)
                && let Some(dir) = self.store.generation(&id)
            {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }
}

#[derive(Debug, PartialEq)]
struct Release {
    version: String,
    tarball: String,
    /// Lower-case hexadecimal, as the checksum tools print it.
    sha512: String,
}

/// The newest stable, not deprecated release that `range` accepts. Harness
/// declares a caret range; any other form is refused rather than guessed.
fn select_release(listing: &Value, range: &str) -> io::Result<Release> {
    let floor = range
        .strip_prefix('^')
        .and_then(stable)
        .filter(|floor| floor[0] > 0)
        .ok_or_else(|| io::Error::other(format!("Unsupported Pi AI version range {range:?}.")))?;
    let (_, version, dist) = listing["versions"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, release)| release["deprecated"].as_str().is_none_or(str::is_empty))
        .filter_map(|(version, release)| Some((stable(version)?, version, &release["dist"])))
        .filter(|(key, ..)| key[0] == floor[0] && *key >= floor)
        .max_by_key(|(key, ..)| *key)
        .ok_or_else(|| io::Error::other("Registry returned no compatible stable Pi AI version."))?;
    let tarball = dist["tarball"]
        .as_str()
        .filter(|url| url.starts_with(REGISTRY));
    let sha512 = dist["integrity"]
        .as_str()
        .into_iter()
        .flat_map(str::split_whitespace)
        .find_map(|hash| hash.strip_prefix("sha512-"))
        .and_then(|hash| base64::engine::general_purpose::STANDARD.decode(hash).ok())
        .filter(|hash| hash.len() == 64);
    let (Some(tarball), Some(sha512)) = (tarball, sha512) else {
        return Err(io::Error::other(format!(
            "Registry returned no verifiable download for Pi AI {version}."
        )));
    };
    Ok(Release {
        version: version.clone(),
        tarball: tarball.into(),
        sha512: sha512.iter().map(|byte| format!("{byte:02x}")).collect(),
    })
}

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;
