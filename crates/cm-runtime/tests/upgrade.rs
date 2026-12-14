// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[allow(dead_code)]
#[path = "fixture/extensions.rs"]
mod extensions;
#[allow(dead_code)]
mod fixture;
#[path = "fixture/managed.rs"]
mod managed;
use cm_runtime::{
    config::Options,
    store::{Change, Inspect, OpenOptions, Store},
};
use serde_json::json;
use std::fs;

#[test]
fn check_materialize_state_and_inject_commit_faults() {
    let Some(home) = managed::start("check_materialize_state_and_inject_commit_faults") else {
        return;
    };
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    let package = fixture::fixture("state-one", false);
    store.change(Change::Install(&package.archive)).unwrap();
    cm_runtime::state::write(&home, "example", "value", b"source").unwrap();
    let source = store.change(Change::Disable("example")).unwrap();
    let original = fs::read(home.join("current")).unwrap();
    let candidate = home.with_file_name("candidate");
    let preview = store.upgrade(&candidate, true, &[]).unwrap();
    assert_eq!(preview["source_generation"], source["generation"]);
    assert_eq!(preview["committed"], false);
    assert_eq!(preview["verified"], false);
    assert_eq!(preview["already_native_executed"], false);
    assert!(!candidate.exists());
    assert!(store.upgrade(&home, true, &[]).is_err());
    let busy = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(home.join(".cm-write.lock"))
        .unwrap();
    busy.try_lock().unwrap();
    assert!(store.upgrade(&candidate, true, &[]).is_err());
    drop(busy);
    #[cfg(feature = "fault-injection")]
    for (name, kind) in [
        ("copy", Some(std::io::ErrorKind::Other)),
        ("enospc", Some(std::io::ErrorKind::StorageFull)),
        ("pre-rename", None),
        ("post-rename", None),
    ] {
        let target = home.with_file_name(name);
        let commit = || store.upgrade(&target, false, &[]);
        let after = name == "post-rename";
        let error = match kind {
            Some(kind) => cm_runtime::fail_copy(kind, commit),
            None => cm_runtime::fail_switch(after, commit),
        }
        .unwrap_err();
        assert_eq!(target.join("current").is_file(), after, "{name}: {error}");
        assert_eq!(error.code == "committed_durability", after);
        if after {
            cm_runtime::plan::prepare(&target).unwrap();
        }
        assert_eq!(fs::read(home.join("current")).unwrap(), original);
    }
    let result = store.upgrade(&candidate, false, &[]).unwrap();
    assert_eq!(result["committed"], true);
    assert_eq!(result["target_lock_sha256"], preview["target_lock_sha256"]);
    let upgraded = Store::open(OpenOptions {
        home: &candidate,
        config: &options,
    })
    .unwrap();
    assert_eq!(
        upgraded.inspect(Inspect::List).unwrap()["mods"]["example"]["enabled"],
        false
    );
    let data = |home: &std::path::Path| {
        let row =
            cm_runtime::state::run(home, cm_runtime::state::Command::Path("example"), &options)
                .unwrap();
        std::path::Path::new(row["path"].as_str().unwrap()).join("value")
    };
    assert_eq!(fs::read(data(&candidate)).unwrap(), b"source");
    cm_runtime::state::write(&candidate, "example", "value", b"new").unwrap();
    assert_eq!(fs::read(data(&home)).unwrap(), b"source");
    assert!(store.upgrade(&candidate, false, &[]).is_err());
    assert_eq!(fs::read(home.join("current")).unwrap(), original);
}

#[test]
fn reject_source_drift_and_invalid_variants() {
    use sha2::{Digest, Sha256};
    let Some(home) = managed::start("reject_source_drift_and_invalid_variants") else {
        return;
    };
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    let package = fixture::fixture("release-one", false);
    let source = store.change(Change::Install(&package.archive)).unwrap();
    let target = home.with_file_name("candidate");
    let active = home.join("current");
    let original = fs::read(&active).unwrap();
    let denied = || {
        assert!(store.upgrade(&target, true, &[]).is_err());
        assert!(!target.exists());
    };
    fs::write(&active, b"{}").unwrap();
    denied();
    let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
    record["host"]["inventory_sha256"] = json!("0".repeat(64));
    fs::write(&active, record.to_string()).unwrap();
    denied();
    let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let manifest = home
        .join("generations")
        .join(source["generation"].as_str().unwrap())
        .join("manifest.json");
    let mut altered: serde_json::Value =
        serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    altered["lock_sha256"] = json!("0".repeat(64));
    let bytes = serde_json::to_vec(&altered).unwrap();
    let id = format!("{:x}", Sha256::digest(&bytes));
    let alt = home.join("generations").join(&id);
    fs::create_dir(&alt).unwrap();
    fs::write(alt.join("manifest.json"), bytes).unwrap();
    record["generation"] = json!(id);
    fs::write(&active, record.to_string()).unwrap();
    denied();
    fs::write(&active, &original).unwrap();
    let config = home.join("cm-runtime.toml");
    fs::write(&config, "format_version=2\nenabled=[]").unwrap();
    denied();
    fs::remove_file(config).unwrap();
    let object = home
        .join("store")
        .join(source["installed"]["example"].as_str().unwrap());
    let file = object.join("mode.txt");
    let old = fs::read(&file).unwrap();
    fs::write(&file, b"modified").unwrap();
    denied();
    fs::write(&file, old).unwrap();
    let moved = home.with_file_name("moved");
    fs::rename(&home, &moved).unwrap();
    denied();
    fs::rename(moved, &home).unwrap();
    let newer = fixture::fixture("release-two", false);
    assert!(store.upgrade(&target, true, &[newer.archive]).is_err());
    assert!(
        store
            .upgrade(
                &target,
                true,
                &[package.archive.clone(), package.archive.clone()]
            )
            .is_err()
    );
    let other = extensions::package();
    extensions::install(
        &other,
        "peer",
        json!([{"kind":"service","id":"say","resource":"peer/say"}]),
        "",
    );
    let peer = fs::read_dir(other.home.join("mods"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(
        store
            .upgrade(&target, true, std::slice::from_ref(&peer))
            .is_err()
    );
    store.change(Change::Install(&peer)).unwrap();
    let source = package.home.parent().unwrap().join("source");
    let file = source.join("mod.toml");
    let initial = fs::read_to_string(&file).unwrap();
    for extra in ["dependencies.missing='^1'", "conflicts=['peer']"] {
        fs::write(&file, format!("{extra}\n{initial}")).unwrap();
        let (name, bytes) = cm_runtime::pack_cmod(&source).unwrap();
        let variant = source.parent().unwrap().join(name);
        fs::write(&variant, bytes).unwrap();
        let err = store.upgrade(&target, true, &[variant]).unwrap_err();
        assert!(
            matches!(
                err.code.as_str(),
                "missing_dependency" | "declared_conflict" | "conflict"
            ),
            "{err:?}"
        );
    }
    assert!(!target.exists());
    assert_eq!(
        store.upgrade(&target, true, &[package.archive]).unwrap()["declared_compatible"],
        true
    );
}
