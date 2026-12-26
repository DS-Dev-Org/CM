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

const TEST_VALUE: &str = "cm-only-fixture-key";
#[test]
fn settings_apply_between_turns_without_public_values() {
    let Some(home) = managed::start("settings_apply_between_turns_without_public_values") else {
        return;
    };
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    let p = extensions::management();
    let archive = fs::read_dir(p.home.join("mods"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    store.change(Change::Install(&archive)).unwrap();
    let runtime = home.join("cm-runtime.toml");
    let disk = "[modules.startup]\nbanner='off'\n";
    fs::write(&runtime, disk).unwrap();
    assert_eq!(
        store.inspect(Inspect::List).unwrap()["disabled"]["banner"],
        json!(["user"])
    );
    let overlay = Options {
        profile: None,
        overrides: vec!["modules.startup.banner=on".into()],
    };
    let overridden = Store::open(OpenOptions {
        home: &home,
        config: &overlay,
    })
    .unwrap();
    assert!(overridden.inspect(Inspect::List).unwrap()["disabled"]["banner"].is_null());
    assert_eq!(
        overridden.inspect(Inspect::Doctor).unwrap()["lock"],
        "current"
    );
    assert_eq!(fs::read_to_string(&runtime).unwrap(), disk);
    let config = |edit, secret| store.config(Some("translate"), edit, secret);
    let panel = store.config(None, None, false).unwrap();
    assert_eq!(panel["translate"]["target_lang"]["value"], "fr");
    assert_eq!(panel["translate"]["attempts"]["value"].as_u64(), Some(3));
    assert_eq!(panel["translate"]["api_key"]["value"], "<redacted>");
    let invalid = config(Some(("attempts", "abc")), false).unwrap_err();
    assert!(
        invalid.to_string().contains("attempts: expected integer"),
        "{invalid}"
    );
    assert!(!invalid.to_string().contains("abc"));
    assert!(config(Some(("api_key", TEST_VALUE)), false).is_err());
    assert!(config(Some(("target_lang", TEST_VALUE)), true).is_err());
    assert!(!home.join("config/translate.toml").exists());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let hub = cm_runtime::runtime::Hub::start(&home, &options)
                .await
                .unwrap();
            let query = || async {
                let thread = hub.thread();
                let turn = thread.turn();
                let data = turn
                    .dispatch("translate", "settings", b"{}".to_vec(), fixture::WAIT)
                    .unwrap()
                    .await
                    .unwrap();
                serde_json::from_slice::<serde_json::Value>(&data).unwrap()["message"].clone()
            };
            let first = hub.begin_turn().await;
            assert_eq!(query().await, json!("CM-SETTINGS-fr-false"));
            config(Some(("target_lang", "en")), false).unwrap();
            let panel = config(Some(("api_key", TEST_VALUE)), true).unwrap();
            let doctor = store.inspect(Inspect::Doctor).unwrap();
            let location = &doctor["secret_storage"]["translate"]["api_key"];
            assert!(
                [
                    "private file",
                    "Windows Credential Manager",
                    "Secret Service",
                    "macOS Keychain"
                ]
                .contains(&location.as_str().unwrap())
            );
            #[cfg(target_os = "macos")]
            assert_eq!(location, "macOS Keychain");
            for value in [
                panel,
                doctor.clone(),
                store.inspect(Inspect::List).unwrap(),
                store.inspect(Inspect::Plan).unwrap(),
            ] {
                assert!(!value.to_string().contains(TEST_VALUE));
            }
            let plain = fs::read_to_string(home.join("config/translate.toml")).unwrap();
            assert!(
                !plain.contains(TEST_VALUE) && !plain.contains("api_key") && plain.contains("en")
            );
            let file = home.join("secrets/translate.toml");
            assert_eq!(
                fs::read_to_string(&file).unwrap().contains(TEST_VALUE),
                location == "private file"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(file).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            assert_eq!(query().await, json!("CM-SETTINGS-fr-false"));
            drop(first);
            let second = hub.begin_turn().await;
            let actual = query().await;
            config(Some(("api_key", "")), true).unwrap();
            assert_eq!(
                actual,
                json!("CM-SETTINGS-en-true"),
                "{}",
                hub.lifecycle_status()
            );
            drop(second);
            let third = hub.begin_turn().await;
            assert_eq!(query().await, json!("CM-SETTINGS-en-false"));
            drop(third);
            hub.finish().await;
        });
}

#[test]
fn invalid_declarations_fail_before_packaging() {
    let p = extensions::management();
    let source = p.home.parent().unwrap().join("source");
    let path = source.join("mod.toml");
    let spec: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for key in ["api_key", "attempts"] {
        let mut invalid = spec.clone();
        invalid["settings"][key]
            .as_table_mut()
            .unwrap()
            .insert("default".into(), TEST_VALUE.into());
        fs::write(&path, toml::to_string(&invalid).unwrap()).unwrap();
        let error = cm_runtime::pack_cmod(&source).unwrap_err();
        assert!(!error.to_string().contains(TEST_VALUE));
        assert!(error.message.contains(key));
    }
}
