use super::*;
use std::process::Output;

const CHILD: &str = "DSHRS_OVERLAY_TEST_ROOT";

// `node` stands in for Harness's Node.js: it answers the plugin calls. `curl`
// serves the registry fixtures. Checksums and archives use the real tools.
const NODE: &str = r#"#!/bin/sh
set -eu
[ "$1" = -e ] && [ "$3" = -- ] && [ -f "$4" ] && [ "$ELECTRON_RUN_AS_NODE" = 1 ] || exit 91
root=$DSHRS_OVERLAY_TEST_ROOT
printf 'node %s\n' "$5" >> "$root/calls"
case "$5" in
    probe) /bin/cat "$root/probe.json" ;;
    overlay)
        [ ! -f "$root/merge-fails" ] || { printf 'fixture merge failed\n' >&2; exit 42; }
        printf '{"added":2,"corrected":1,"skipped":0}\n' ;;
    *) exit 92 ;;
esac
"#;
const CURL: &str = r#"#!/bin/sh
set -eu
root=$DSHRS_OVERLAY_TEST_ROOT
out=
while [ "$#" -gt 0 ]; do
    case "$1" in -o) out=$2; shift ;; esac
    url=$1
    shift
done
printf 'curl %s\n' "$url" >> "$root/calls"
case "$url" in
    https://registry.npmjs.org/@earendil-works/pi-ai) /bin/cat "$root/registry.json" ;;
    https://registry.npmjs.org/pi-*.tgz) /bin/cp "$root/${url##*/}" "$out" ;;
    *) exit 93 ;;
esac
"#;

struct Fixture {
    root: PathBuf,
    dsh: PathBuf,
}

fn tool(command: &mut Command) -> Output {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    output
}

impl Fixture {
    fn new(root: PathBuf) -> Self {
        let bin = root.join("bin");
        for (name, script) in [("node", NODE), ("curl", CURL)] {
            fs::write(bin.join(name), script).unwrap();
            fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        // An npm install: `.bin/dsh` is a link to the package's own script.
        let package = root.join("runtime/node_modules/@deepseek-ai/dsh");
        fs::create_dir_all(package.join("lib")).unwrap();
        fs::write(package.join("lib/bin.js"), "").unwrap();
        fs::write(package.join(MANIFEST), r#"{"version":"0.3.0-rc.5"}"#).unwrap();
        let dsh = root.join("runtime").join(DSH);
        fs::create_dir_all(dsh.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("../@deepseek-ai/dsh/lib/bin.js", &dsh).unwrap();
        let fixture = Self { root, dsh };
        fixture.installed("1.9.0");
        fixture
    }

    fn installed(&self, version: &str) {
        let probe = json!({"adapter": "a", "range": "^1.9.0", "catalog": version, "schema": 6});
        fs::write(self.root.join("probe.json"), probe.to_string()).unwrap();
    }

    /// Publishes one release, archived like the real package.
    fn publish(&self, version: &str, schema: u64) {
        let build = self.root.join(format!("build-{version}"));
        let data = build.join(DATA);
        fs::create_dir_all(&data).unwrap();
        fs::write(
            data.join(".manifest.json"),
            json!({ "schemaVersion": schema }).to_string(),
        )
        .unwrap();
        fs::write(
            data.join("openai.json"),
            json!({"responses": {
                "chat:new": {"id": "new", "type": "chat"},
                "image:pic": {"id": "pic", "type": "image"},
            }})
            .to_string(),
        )
        .unwrap();
        let archive = self.root.join(format!("pi-{version}.tgz"));
        tool(
            Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&build)
                .arg("package"),
        );
        let digest = if cfg!(target_os = "macos") {
            tool(Command::new("shasum").args(["-a", "512"]).arg(&archive))
        } else {
            tool(Command::new("sha512sum").arg(&archive))
        };
        let hex = String::from_utf8(digest.stdout).unwrap();
        let bytes: Vec<u8> = (0..128)
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let integrity = format!(
            "sha512-{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        let listing = json!({"versions": {version: {"dist": {
            "tarball": format!("{REGISTRY}pi-{version}.tgz"), "integrity": integrity,
        }}}});
        fs::write(self.root.join("registry.json"), listing.to_string()).unwrap();
    }

    fn run(&self, rollback: bool) -> io::Result<String> {
        let mut job = Job::start(
            self.dsh.to_str().unwrap(),
            rollback,
            crate::wake::Waker::detached(),
        )?;
        let started = Instant::now();
        loop {
            if let Some(result) = job.poll() {
                return result;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn overlay(&self) -> Overlay {
        Overlay::find(self.dsh.to_str().unwrap()).unwrap().unwrap()
    }

    /// The selected catalog, found again as the next launch does.
    fn selected(&self) -> Option<Value> {
        let selected = self.overlay().selected().unwrap()?;
        Some(serde_json::from_slice(&fs::read(selected.file).unwrap()).unwrap())
    }

    fn generations(&self) -> usize {
        fs::read_dir(self.overlay().store.0)
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("generation-")
            })
            .count()
    }
}

fn isolated(test: &str, run: impl FnOnce(Fixture)) {
    if let Some(root) = env::var_os(CHILD) {
        return run(Fixture::new(root.into()));
    }
    let tmp = env::temp_dir().canonicalize().unwrap();
    let root = tmp.join(format!("overlay-{}-{test}", std::process::id()));
    fs::create_dir_all(root.join("bin")).unwrap();
    let _cleanup = Stage(root.clone());
    let module = module_path!().split_once("::").unwrap().1;
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
        .env_clear()
        .env(CHILD, &root)
        .env("HOME", &root)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("TMPDIR", &root)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn updates_select_prune_and_roll_back() {
    isolated("updates_select_prune_and_roll_back", |f| {
        assert_eq!(f.selected(), None);
        assert_eq!(f.run(true).unwrap(), "No catalog update to roll back.");
        f.publish("1.10.0", 6);
        let message = f.run(false).unwrap();
        assert!(
            message.contains("1.9.0 → 1.10.0: 2 added, 1 corrected"),
            "{message}"
        );
        // Only chat models are kept, and nothing of the download remains.
        assert_eq!(
            f.selected().unwrap(),
            json!({"version": "1.10.0", "base": "1.9.0",
                "providers": {"openai": [{"id": "new", "type": "chat"}]}})
        );
        let dir = f.overlay().selected().unwrap().unwrap().file;
        let files = fs::read_dir(dir.parent().unwrap()).unwrap().count();
        assert_eq!(files, 1);
        assert!(
            f.run(false)
                .unwrap()
                .contains("1.10.0 is already up to date")
        );

        for version in ["1.11.0", "1.12.0"] {
            f.publish(version, 6);
            f.run(false).unwrap();
        }
        assert_eq!(f.generations(), 2, "active and previous");
        assert!(f.run(true).unwrap().contains("rolled back"));
        assert_eq!(f.selected().unwrap()["version"], "1.11.0");
        assert!(f.run(true).unwrap().contains("rolled back"));
        assert_eq!(f.selected(), None);

        // Pi AI changed under the same Harness version: compare with what is
        // installed, not with an update that no longer applies.
        f.run(false).unwrap();
        f.installed("1.12.0");
        assert!(
            f.run(false)
                .unwrap()
                .contains("1.12.0 is already up to date")
        );
    });
}

#[test]
fn failed_updates_keep_the_selection() {
    isolated("failed_updates_keep_the_selection", |f| {
        f.publish("1.10.0", 6);
        f.run(false).unwrap();
        let before = f.selected();
        let fails = |message: &str| {
            let error = f.run(false).unwrap_err().to_string();
            assert!(error.contains(message), "{message}: {error}");
            assert_eq!(f.selected(), before);
            assert_eq!(f.generations(), 1, "{message}");
        };
        f.publish("1.11.0", 7);
        fails("format this Harness does not know");
        f.publish("1.11.0", 6);
        fs::write(f.root.join("merge-fails"), "").unwrap();
        fails("fixture merge failed");
        fs::remove_file(f.root.join("merge-fails")).unwrap();
        // Appended, because archives of the same files can be byte-identical.
        let archive = f.root.join("pi-1.11.0.tgz");
        let mut bytes = fs::read(&archive).unwrap();
        bytes.push(b'x');
        fs::write(&archive, bytes).unwrap();
        fails("failed its checksum");
    });
}

#[test]
fn a_harness_update_starts_from_its_own_models() {
    isolated("a_harness_update_starts_from_its_own_models", |f| {
        f.publish("1.10.0", 6);
        f.run(false).unwrap();
        let manifest = f
            .root
            .join("runtime/node_modules/@deepseek-ai/dsh/package.json");
        fs::write(&manifest, r#"{"version":"0.3.0"}"#).unwrap();
        assert_eq!(f.selected(), None);
        fs::write(&manifest, r#"{"version":"../../x"}"#).unwrap();
        assert!(Overlay::find(f.dsh.to_str().unwrap()).unwrap().is_none());
    });
}

#[test]
fn desktop_resolves_packages_from_its_own_archive() {
    isolated("desktop_resolves_packages_from_its_own_archive", |f| {
        let app = f.root.join("DeepSeek Harness.app");
        for (file, text) in [
            (
                "Contents/Info.plist",
                "<key>CFBundleShortVersionString</key><string>0.3.0-rc.5</string>",
            ),
            ("Contents/MacOS/DeepSeek Harness", ""),
            ("Contents/Resources/runtime/cli/bin/dsh", ""),
        ] {
            let path = app.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let dsh = app.join("Contents/Resources/runtime/cli/bin/dsh");
        let overlay = Overlay::find(dsh.to_str().unwrap()).unwrap().unwrap();
        assert_eq!(overlay.node, app.join("Contents/MacOS/DeepSeek Harness"));
        assert!(overlay.anchor.ends_with("dsh-desktop-host/lib/cli.js"));
        assert_eq!(
            overlay.store.0,
            f.root.join("data/dshrs/catalog/desktop-0.3.0-rc.5")
        );
    });
}

#[test]
fn the_newest_compatible_release_must_be_verifiable() {
    let release = |integrity: &str, tarball: &str| json!({"dist": {"integrity": integrity, "tarball": tarball}});
    let good = format!("sha512-{}==", "A".repeat(86));
    let url = format!("{REGISTRY}x.tgz");
    let mut old = release(&good, &url);
    old["deprecated"] = json!("broken");
    let listing = json!({"versions": {
        "1.8.0": release(&good, &url), "1.9.2": release(&good, &url), "1.10.0": release(&good, &url),
        "1.11.0": old, "1.12.0-rc.1": release(&good, &url), "2.0.0": release(&good, &url),
    }});
    let found = select_release(&listing, "^1.9.0").unwrap();
    assert_eq!(
        (found.version.as_str(), found.sha512.len()),
        ("1.10.0", 128)
    );
    for range in [">=1.9.0", "^0.9.0", "1.x"] {
        assert!(select_release(&listing, range).is_err(), "{range}");
    }
    assert!(select_release(&listing, "^3.0.0").is_err());
    for (integrity, tarball) in [
        ("sha1-AAAA", url.as_str()),
        ("sha512-AAAA", &url),
        (&good, "https://example.com/x.tgz"),
    ] {
        let listing = json!({"versions": {"1.9.0": release(integrity, tarball)}});
        assert!(select_release(&listing, "^1.9.0").is_err());
    }
}

#[test]
fn launch_rows_gate_the_adapter_and_leave_its_config_alone() {
    let selected = Selected {
        anchor: "/a \"b\"/cli.js".into(),
        file: "/c/catalog.json".into(),
    };
    let overlay = crate::optimization::Optimization::prepare("sdk", Some(&selected))
        .unwrap()
        .unwrap();
    let patch = fs::read_to_string(overlay.patch()).unwrap();
    assert!(patch.starts_with(crate::optimization::PATCH));
    // A `config` on the adapter's row would make its settings read-only.
    assert!(patch.ends_with("- id: llm-pi-ai\n  inject: [dshrsCatalog]\n"));
    assert!(patch.contains(r#""anchor":"/a \"b\"/cli.js""#));
    let plugin = overlay.patch().with_file_name("dshrs-catalog.mjs");
    assert_eq!(fs::read_to_string(plugin).unwrap(), PLUGIN);
}
