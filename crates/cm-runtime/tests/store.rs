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
fn install_replace_toggle_rollback_scan_and_reject() {
    let Some(home) = managed::start("install_replace_toggle_rollback_scan_and_reject") else {
        return;
    };
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    cm_runtime::runtime::create_home(&home).unwrap();
    fs::remove_dir(home.join("mods")).unwrap();
    fs::write(home.join("cm-runtime.toml"), "modules.startup.banner=false").unwrap();
    let one = fixture::fixture("release-one", false);
    let two = fixture::fixture("release-two", false);
    let initial = store
        .change(Change::Install(&one.archive))
        .unwrap_or_else(|e| panic!("{}", e.message));
    let list = store.inspect(Inspect::List).unwrap();
    assert_eq!(list["disabled"]["banner"], json!(["user"]));
    let row = &list["mods"]["example"];
    assert_eq!(row["tier"], "unlisted");
    assert_eq!(row["enabled"], true);
    assert_eq!(row["id"], "example");
    assert!(row["disabled_reason"].is_null());
    assert_eq!(row["extensions"][0]["resource"], "example__echo");
    assert_eq!(store.inspect(Inspect::Doctor).unwrap()["lock"], "current");
    let id = initial["generation"].as_str().unwrap();
    let old = initial["installed"]["example"].as_str().unwrap();
    let record = home.join("generations").join(id).join("manifest.json");
    let previous = fs::read(&record).unwrap();
    let active = || fs::read(home.join("current")).unwrap();
    let original = active();
    assert!(home.join("store").join(old).join("mod.toml").is_file());
    assert!(store.change(Change::Install(&two.archive)).is_err());
    assert!(
        store
            .change(Change::Replace {
                id: "example",
                package: &two.archive,
                from: &"a".repeat(64)
            })
            .is_err()
    );
    assert!(store.change(Change::Disable("missing")).is_err());
    assert!(store.rollback("../bad", None).is_err());
    let bad = home.join("mods/broken.cmod");
    fs::write(&bad, b"corrupt").unwrap();
    assert!(store.change(Change::Scan).is_err());
    fs::remove_file(bad).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(home.join(".cm-write.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(store.change(Change::Disable("example")).is_err());
    drop(lock);
    assert_eq!(active(), original);
    let disabled = store.change(Change::Disable("example")).unwrap();
    assert_eq!(disabled["enabled"], json!([]));
    let list = store.inspect(Inspect::List).unwrap();
    assert!(list["mods"]["example"]["disabled_reason"].is_string());
    let replaced = store
        .change(Change::Replace {
            id: "example",
            package: &two.archive,
            from: old,
        })
        .unwrap();
    assert_ne!(replaced["installed"], initial["installed"]);
    assert_eq!(replaced["enabled"], json!([]));
    assert_eq!(
        store.change(Change::Enable("example")).unwrap()["enabled"],
        json!(["example"])
    );
    assert_eq!(
        store.inspect(Inspect::List).unwrap()["mods"]["example"]["version"],
        "1.1.0"
    );
    assert_eq!(
        store.rollback(id, None).unwrap()["installed"],
        initial["installed"]
    );
    assert_eq!(fs::read(record).unwrap(), previous);
    assert_eq!(
        store.change(Change::Remove("example")).unwrap()["installed"],
        json!({})
    );
    fs::copy(&one.archive, home.join("mods/one.cmod")).unwrap();
    fs::write(home.join("mods/new.part"), b"incomplete").unwrap();
    assert_eq!(store.change(Change::Scan).unwrap()["installed"], json!({}));
    let third = fixture::fixture("release-three", false);
    fs::remove_file(home.join("mods/one.cmod")).unwrap();
    fs::copy(third.archive, home.join("mods/new.cmod")).unwrap();
    assert_eq!(
        store.change(Change::Scan).unwrap()["enabled"],
        json!(["example"])
    );
    fs::write(home.join("environments.toml"), "").unwrap();
    assert!(
        Store::open(OpenOptions {
            home: &home,
            config: &options
        })
        .is_err()
    );
    let legacy = home.with_file_name("legacy");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("cm-profile.json"), b"legacy").unwrap();
    assert!(
        Store::open(OpenOptions {
            home: &legacy,
            config: &options
        })
        .unwrap()
        .change(Change::Scan)
        .is_err()
    );
    assert_eq!(fs::read(legacy.join("cm-profile.json")).unwrap(), b"legacy");
}

#[test]
fn scan_and_upgrade_above_fifty_mods() {
    let Some(home) = managed::start("scan_and_upgrade_above_fifty_mods") else {
        return;
    };
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    store.change(Change::Scan).unwrap();
    let inputs = cm_test_support::TempHome::new().unwrap();
    fs::create_dir(inputs.path().join("mods")).unwrap();
    let mut variants = Vec::new();
    for n in 0..51 {
        let file = fixture::theme(inputs.path(), &format!("theme-{n}"));
        fs::copy(&file, home.join("mods").join(file.file_name().unwrap())).unwrap();
        variants.push(file);
    }
    let receipt = store.change(Change::Scan).unwrap();
    assert_eq!(receipt["installed"].as_object().unwrap().len(), 51);
    let prepared = cm_runtime::plan::prepare(&home).unwrap();
    assert_eq!(prepared.plan().mods.len(), 51);
    drop(prepared);
    let target = home.with_file_name("candidate");
    store.upgrade(&target, true, &variants).unwrap();
    variants.push(variants[0].clone());
    assert!(store.upgrade(&target, true, &variants).is_err());
}

#[test]
fn five_cached_mods_isolate_one_corrupt_library() {
    let Some(home) = managed::start("five_cached_mods_isolate_one_corrupt_library") else {
        return;
    };
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    store.change(Change::Scan).unwrap();
    let p = extensions::package();
    for id in ["first", "second", "third", "fourth", "fifth"] {
        extensions::install(
            &p,
            id,
            json!([{"kind":"service","id":"run","resource":format!("{id}/run")}]),
            "",
        );
    }
    for file in fs::read_dir(p.home.join("mods")).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), home.join("mods").join(file.file_name())).unwrap();
    }
    let receipt = store.change(Change::Scan).unwrap();
    let check = || cm_runtime::plan::prepare(&home).unwrap().plan().mods.len();
    #[cfg(feature = "fault-injection")]
    assert_eq!(cm_runtime::count_package_hashes(check), (5, 0));
    assert_eq!(check(), 5);
    let root = home
        .join("store")
        .join(receipt["installed"]["third"].as_str().unwrap());
    let binary = fs::read_dir(root)
        .unwrap()
        .map(|d| d.unwrap().path())
        .find(|p| {
            p.extension()
                .is_some_and(|e| e == std::env::consts::DLL_EXTENSION)
        })
        .unwrap();
    let mut bytes = fs::read(&binary).unwrap();
    bytes[0] ^= 1;
    fs::write(binary, bytes).unwrap();
    #[cfg(feature = "fault-injection")]
    assert_eq!(
        cm_runtime::count_package_hashes(|| cm_runtime::plan::prepare(&home).is_err()),
        (true, 1)
    );
    let hub = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(cm_runtime::runtime::Hub::start(&home, &options))
        .unwrap();
    assert_eq!(hub.extensions().bindings.len(), 4);
    let list = store.inspect(Inspect::List).unwrap();
    assert_eq!(list["mods"]["third"]["enabled"], false);
    assert!(
        list["mods"]["third"]["disabled_reason"]
            .as_str()
            .unwrap()
            .contains("SHA-256")
    );
    assert!(
        store.inspect(Inspect::Doctor).unwrap()["notices"]
            .to_string()
            .contains("SHA-256")
    );
    assert!(
        hub.extensions()
            .notices
            .iter()
            .any(|s| s.contains("third") && s.contains("SHA-256"))
    );
}

#[cfg(feature = "fault-injection")]
#[test]
fn interrupted_install_preserves_current() {
    let Some(home) = managed::start("interrupted_install_preserves_current") else {
        return;
    };
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    store.change(Change::Scan).unwrap();
    let old = fs::read(home.join("current")).unwrap();
    let package = fixture::fixture("normal", false);
    let install = || store.change(Change::Install(&package.archive));
    assert!(cm_runtime::fail_copy(std::io::ErrorKind::StorageFull, install).is_err());
    assert!(cm_runtime::fail_switch(false, install).is_err());
    assert_eq!(old, fs::read(home.join("current")).unwrap());
    assert!(
        cm_runtime::plan::prepare(&home)
            .unwrap()
            .plan()
            .mods
            .is_empty()
    );
    install().unwrap();
}
