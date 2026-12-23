use super::*;

#[test]
fn release_selection_obeys_channel_and_ignores_invalid_tags() {
    let releases = r#"[
          {"tag_name":"v0.10.0","draft":false,"prerelease":true},
          {"tag_name":"v0.9.0","draft":false,"prerelease":false},
          {"tag_name":"v99.0.0","draft":true,"prerelease":false},
          {"tag_name":"v100.0.0-rc.1","draft":false,"prerelease":true},
          {"tag_name":"v101.0.0.1","draft":false,"prerelease":false}
        ]"#;
    assert_eq!(select_release(releases, "preview").unwrap(), "0.10.0");
    assert_eq!(select_release(releases, "stable").unwrap(), "0.9.0");
    assert!(select_release(releases, "other").is_err());
    assert!(select_release("[]", "preview").is_err());
    assert!(select_release("not json", "preview").is_err());
    for invalid in ["01.0.0", "+1.0.0", "18446744073709551616.0.0", "1.2.3-rc.1"] {
        assert!(compare_versions(invalid, "0.0.0").is_none());
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
        fs::create_dir_all(&target).unwrap();
        let parent = target.canonicalize().unwrap();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = parent.join(format!("dshrs-{label}-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let parent = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .canonicalize()
            .unwrap();
        assert_eq!(self.0.parent(), Some(parent.as_path()));
        assert!(
            !fs::symlink_metadata(&self.0)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn manifest_has_the_reviewed_pin_and_targets() {
    let m = manifest().unwrap();
    assert_eq!(m.harness_version, "0.3.0-rc.4");
    assert_eq!(
        m.harness_source_commit,
        "22a53e17f6b4c38096bfa655da76c46f2f9887b3"
    );
    assert_eq!(m.supported_platforms.len(), 3);
    assert!(m.sdk_bridge_compatibility.contains("bridge-v5"));
}

#[test]
fn target_detection_covers_declared_platforms_only() {
    assert_eq!(platform_target("macos", "aarch64"), "aarch64-apple-darwin");
    assert_eq!(
        platform_target("linux", "aarch64"),
        "aarch64-unknown-linux-gnu"
    );
    assert_eq!(
        platform_target("linux", "x86_64"),
        "x86_64-unknown-linux-gnu"
    );
    assert_eq!(platform_target("windows", "x86_64"), "unsupported");
}

#[test]
fn updates_may_change_harness_but_not_package_or_platform() {
    let current = manifest().unwrap();
    let mut candidate = current.clone();
    candidate.frontend_version = "0.2.0".into();
    candidate.harness_version = "0.4.0".into();
    candidate.sdk_bridge_compatibility = "changed".into();
    candidate.release_channel = "stable".into();
    assert!(installable(&candidate, &current, "aarch64-apple-darwin"));
    assert!(!installable(&candidate, &current, "unsupported"));
    candidate.harness_package = "other".into();
    assert!(!installable(&candidate, &current, "aarch64-apple-darwin"));
}

#[test]
fn release_version_order_is_numeric() {
    assert!(compare_versions("0.10.0", "0.9.9").unwrap().is_gt());
    assert!(compare_versions("0.2.0", "0.10.0").unwrap().is_lt());
    assert!(compare_versions("v1.0.0", "0.9.9").is_none());
}

#[test]
fn node_version_range_obeys_the_manifest_requirement() {
    let requirement = ">=24.22.3 <25.0.0 || >=26.13.1 <27.0.0";
    assert!(node_satisfies("24.30.0", requirement));
    assert!(node_satisfies("24.22.3", requirement));
    assert!(node_satisfies("26.13.1", requirement));
    assert!(node_satisfies("26.14.0", requirement));
    assert!(!node_satisfies("24.22.2", requirement));
    assert!(!node_satisfies("26.13.0", requirement));
    assert!(!node_satisfies("25.0.0", requirement));
    assert!(!node_satisfies("27.0.0", requirement));
    assert!(!node_satisfies("unknown", requirement));
    assert!(!node_satisfies("24.30.0-nightly", requirement));
    assert!(!node_satisfies("26.14.0-nightly", requirement));
}

#[test]
fn runtime_version_path_rejects_traversal() {
    assert!(runtime_dir("../evil").is_err());
}

/// Two installed versions with 0.1.0 selected; returns the rollback record's path.
fn two_versions(root: &Path) -> PathBuf {
    for version in ["0.1.0", "0.2.0"] {
        let dir = root.join("versions").join(version);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("dshrs"), version).unwrap();
    }
    std::os::unix::fs::symlink(root.join("versions/0.1.0"), root.join("current")).unwrap();
    let record = root.join("state/frontend-selection.json");
    atomic_json(&record, &serde_json::json!({"active": "0.1.0"})).unwrap();
    record
}

/// Names in `dir`, to show that nothing staged is left behind.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn selecting_a_version_records_the_previous_one_and_keeps_both() {
    let scratch = Scratch::new("frontend");
    let root = &scratch.0;
    let record = two_versions(root);
    select_frontend_at(root, &record, "0.2.0", "0.1.0", |a, b| fs::rename(a, b)).unwrap();
    assert_eq!(current_frontend_at(root).unwrap().as_deref(), Some("0.2.0"));
    assert_eq!(
        read_json(&record).unwrap(),
        serde_json::json!({"active": "0.2.0", "previous": "0.1.0"})
    );
    assert_eq!(
        fs::read_to_string(root.join("versions/0.1.0/dshrs")).unwrap(),
        "0.1.0"
    );
    assert!(select_frontend_at(root, &record, "0.3.0", "0.2.0", |a, b| fs::rename(a, b)).is_err());
    assert_eq!(current_frontend_at(root).unwrap().as_deref(), Some("0.2.0"));
    assert_eq!(names(root), ["current", "state", "versions"]);
}

#[test]
fn a_failed_selection_switches_back_or_says_that_it_could_not() {
    // Renames happen in this order: launcher, record, launcher back.
    for (failing, selected) in [
        (&[1][..], "0.1.0"),
        (&[2][..], "0.1.0"),
        (&[2, 3][..], "0.2.0"),
    ] {
        let scratch = Scratch::new("select-fault");
        let root = &scratch.0;
        let record = two_versions(root);
        let before = fs::read(&record).unwrap();
        let mut step = 0;
        let error = select_frontend_at(root, &record, "0.2.0", "0.1.0", |from, to| {
            step += 1;
            if step > 1 {
                // The way back needs no new space once the launcher has changed.
                assert!(fs::read_dir(root).unwrap().any(|entry| {
                    let back = entry.unwrap().path().join("back");
                    step == 3 || fs::symlink_metadata(back).is_ok()
                }));
            }
            if failing.contains(&step) {
                return Err(io::Error::other(format!("fault {step}")));
            }
            fs::rename(from, to)
        })
        .unwrap_err()
        .to_string();
        assert_eq!(
            current_frontend_at(root).unwrap().as_deref(),
            Some(selected)
        );
        assert_eq!(fs::read(&record).unwrap(), before, "{failing:?}");
        for fault in failing {
            assert!(error.contains(&format!("fault {fault}")), "{error}");
        }
        if selected == "0.2.0" {
            assert!(error.contains("now runs dshrs 0.2.0"), "{error}");
            assert!(error.contains("versions/0.1.0"), "{error}");
        }
        assert_eq!(names(root), ["current", "state", "versions"]);
        assert_eq!(names(&root.join("state")), ["frontend-selection.json"]);
    }
}

#[test]
fn a_selection_that_cannot_be_prepared_changes_nothing() {
    let scratch = Scratch::new("select-prepare");
    let root = &scratch.0;
    two_versions(root);
    // The record cannot be staged: its directory is a file.
    fs::write(root.join("blocked"), b"").unwrap();
    let record = root.join("blocked/frontend-selection.json");
    let renamed = select_frontend_at(root, &record, "0.2.0", "0.1.0", |_, _| {
        panic!("nothing may be switched")
    });
    assert!(renamed.is_err());
    assert_eq!(current_frontend_at(root).unwrap().as_deref(), Some("0.1.0"));
    assert_eq!(names(root), ["blocked", "current", "state", "versions"]);
}

#[test]
fn release_archive_rejects_links_and_special_files() {
    use std::os::unix::fs::symlink;
    let scratch = Scratch::new("archive-types");
    for kind in ["regular", "extra", "symlink", "hardlink", "fifo"] {
        let dir = scratch.0.join(kind);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("compatibility.json"), b"{}").unwrap();
        let binary = dir.join("dshrs");
        match kind {
            "regular" | "extra" => fs::write(&binary, b"binary").unwrap(),
            "symlink" => symlink("compatibility.json", &binary).unwrap(),
            "hardlink" => fs::hard_link(dir.join("compatibility.json"), &binary).unwrap(),
            "fifo" => assert!(
                Command::new("mkfifo")
                    .arg(&binary)
                    .status()
                    .unwrap()
                    .success()
            ),
            _ => unreachable!(),
        }
        let mut names = vec!["compatibility.json", "dshrs"];
        if kind == "extra" {
            fs::write(dir.join("LICENSE"), b"MIT").unwrap();
            names.push("LICENSE");
        }
        let archive = scratch.0.join(format!("{kind}.tar.gz"));
        assert!(
            Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&dir)
                .args(&names)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            validate_release_archive(&archive).is_ok(),
            matches!(kind, "regular" | "extra"),
            "{kind}"
        );
    }
}

#[test]
fn checksum_verification_rejects_modified_archive() {
    let scratch = Scratch::new("checksum");
    let stage = &scratch.0;
    let archive = "fixture.tar.gz";
    fs::write(stage.join(archive), b"known fixture archive").unwrap();
    let checker = if Command::new("shasum")
        .arg("-a")
        .arg("256")
        .arg("/dev/null")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        "shasum"
    } else {
        "sha256sum"
    };
    let digest = Command::new(checker)
        .current_dir(stage)
        .args(if checker == "shasum" {
            vec!["-a", "256", archive]
        } else {
            vec![archive]
        })
        .output()
        .unwrap();
    assert!(digest.status.success());
    fs::write(stage.join(format!("{archive}.sha256")), digest.stdout).unwrap();
    asset_checksum(stage, archive).unwrap();
    fs::write(stage.join(archive), b"tampered fixture archive").unwrap();
    assert!(asset_checksum(stage, archive).is_err());
}

#[test]
fn saving_one_setting_keeps_the_others() {
    let dir = std::env::temp_dir().join(format!("dshrs-config-{}", std::process::id()));
    let path = dir.join("config.json");
    let one = |key: &str, value: &str| {
        let mut map = serde_json::Map::new();
        map.insert(key.into(), value.into());
        map
    };
    merge_json(&path, one("model", "a/b")).unwrap();
    merge_json(&path, one("theme", "ember")).unwrap();
    merge_json(&path, one("model", "c/d")).unwrap();
    assert_eq!(
        read_json(&path).unwrap(),
        serde_json::json!({"model": "c/d", "theme": "ember"})
    );
    // A file that cannot be read is reported, never replaced.
    fs::write(&path, "{broken").unwrap();
    assert!(merge_json(&path, one("theme", "tide")).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{broken");
    fs::remove_dir_all(&dir).unwrap();
}
