// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 经过托管安装事务和真实原生回调验证轮次切换。
#[allow(dead_code)]
mod fixture;
#[path = "fixture/managed.rs"]
mod managed;

use cm_runtime::{
    config::Options,
    runtime::{DispatchError, Hub},
    store::{Change as Command, OpenOptions, Store},
};
use std::path::Path;

fn run(home: &Path, cmd: Command<'_>) -> serde_json::Value {
    Store::open(OpenOptions {
        home,
        config: &Options::default(),
    })
    .unwrap()
    .change(cmd)
    .unwrap_or_else(|e| panic!("{}: {}", e.code, e.message))
}
fn install(home: &Path, mode: &str) -> String {
    let p = fixture::fixture(mode, false);
    let result = run(home, Command::Install(&p.archive));
    result["installed"]["example"].as_str().unwrap().to_owned()
}
async fn query(hub: &Hub, data: &str) -> Result<String, DispatchError> {
    let owner = hub.thread();
    let turn = owner.turn();
    let view = turn
        .dispatch("example", "echo", data.as_bytes().to_vec(), fixture::WAIT)?
        .await?;
    Ok(String::from_utf8(view).unwrap())
}

fn check(test: &str, body: impl AsyncFnOnce(&Path)) {
    let Some(home) = managed::start(test) else {
        return;
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(body(&home));
}

#[test]
fn installation_and_disable_wait_for_whole_turn() {
    check(
        "installation_and_disable_wait_for_whole_turn",
        async |home| {
            run(home, Command::Scan);
            let hub = Hub::load(home, &Options::default()).await.unwrap();
            let first = hub.begin_turn().await;
            install(home, "first");
            assert_eq!(query(&hub, "echo").await, Err(DispatchError::UnknownTarget));
            drop(first);
            let second = hub.begin_turn().await;
            assert_eq!(query(&hub, "echo").await.unwrap(), "echo");
            run(home, Command::Disable("example"));
            let overlapping = hub.begin_turn().await;
            drop(second);
            hub.refresh().await.unwrap();
            assert_eq!(query(&hub, "still live").await.unwrap(), "still live");
            drop(overlapping);
            let third = hub.begin_turn().await;
            assert_eq!(query(&hub, "echo").await, Err(DispatchError::UnknownTarget));
            run(home, Command::Enable("example"));
            drop(third);
            let _fourth = hub.begin_turn().await;
            assert_eq!(query(&hub, "back").await.unwrap(), "back");
        },
    );
}

fn replace(home: &Path, mode: &str, from: &str) -> serde_json::Value {
    let p = fixture::fixture(mode, false);
    run(
        home,
        Command::Replace {
            id: "example",
            package: &p.archive,
            from,
        },
    )
}

#[test]
fn save_before_checkpoint_load_in_fresh_instance() {
    check(
        "save_before_checkpoint_load_in_fresh_instance",
        async |home| {
            let old = install(home, "state-one");
            let hub = Hub::load(home, &Options::default()).await.unwrap();
            let first = hub.begin_turn().await;
            assert_eq!(query(&hub, "increment").await.unwrap(), "done");
            let result = replace(home, "state-two", &old);
            assert_eq!(result["queued"], true);
            assert_eq!(result["committed"], false);
            assert!(
                Store::open(OpenOptions {
                    home,
                    config: &Options::default()
                })
                .unwrap()
                .change(Command::Disable("example"))
                .is_err()
            );
            assert_eq!(query(&hub, "revision").await.unwrap(), "state-one");
            assert_eq!(query(&hub, "read-count").await.unwrap(), "42/9");
            drop(first);
            let _second = hub.begin_turn().await;
            assert_eq!(query(&hub, "revision").await.unwrap(), "state-two");
            assert_eq!(query(&hub, "read-count").await.unwrap(), "42/0");
            assert!(!home.join(".cm-pending.json").exists());
        },
    );
}

#[test]
fn development_archive_requires_confirmation() {
    check("development_archive_requires_confirmation", async |_home| {
        let p = fixture::fixture("release-one", false);
        let dev = p.home.join("dev");
        std::fs::rename(p.home.join("mods"), &dev).unwrap();
        let path = dev.join(p.archive.file_name().unwrap());
        std::fs::write(
            p.home.join("cm-runtime.toml"),
            "format_version=2\nenabled=['example']\n",
        )
        .unwrap();
        let hub = fixture::load(&p).await.unwrap();
        let new = fixture::fixture("release-two", false);
        std::fs::copy(new.archive, path).unwrap();
        let second = hub.begin_turn().await;
        assert_eq!(query(&hub, "revision").await.unwrap(), "release-one");
        assert!(hub.lifecycle_status().contains("/cm reload"));
        hub.request_reload();
        assert_eq!(hub.retired_count(), 0);
        drop(second);
        let _third = hub.begin_turn().await;
        assert_eq!(query(&hub, "revision").await.unwrap(), "release-two");
        assert_eq!(hub.retired_count(), 1);
    });
}

#[test]
fn three_versions_during_replies_do_not_lock_installation() {
    check(
        "three_versions_during_replies_do_not_lock_installation",
        async |home| {
            let mut sha = install(home, "release-one");
            let hub = Hub::load(home, &Options::default()).await.unwrap();
            let mut current = "release-one";
            for next in ["release-two", "release-three"] {
                let reply = hub.begin_turn().await;
                let owner = hub.thread();
                let original = owner.turn();
                let new = fixture::fixture(next, false);
                let from = sha.clone();
                let path = home.join("store").join(&from);
                let native = std::fs::read_dir(path)
                    .unwrap()
                    .filter_map(Result::ok)
                    .map(|p| p.path())
                    .find(|p| {
                        p.extension()
                            .is_some_and(|s| s == std::env::consts::DLL_EXTENSION)
                    })
                    .unwrap();
                // 原文件没有被系统加载器占用，打开写句柄而不修改对象内容。
                drop(
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(native)
                        .unwrap(),
                );
                let response = original
                    .dispatch("example", "echo", b"slow".to_vec(), fixture::WAIT)
                    .unwrap();
                let result = run(
                    home,
                    Command::Replace {
                        id: "example",
                        package: &new.archive,
                        from: &from,
                    },
                );
                assert_eq!(result["committed"], true);
                assert!(response.await.is_ok());
                assert_eq!(query(&hub, "revision").await.unwrap(), current);
                drop(reply);
                let _between = hub.begin_turn().await;
                assert!(
                    original
                        .dispatch("example", "echo", vec![], fixture::WAIT)
                        .is_err()
                );
                assert_eq!(query(&hub, "revision").await.unwrap(), next);
                sha = result["installed"]["example"].as_str().unwrap().to_owned();
                current = next;
            }
            assert_eq!(hub.retired_count(), 2);
            assert!(hub.lifecycle_status().contains("2 old"));
        },
    );
}

#[test]
fn restart_only_survives_manual_reload() {
    check("restart_only_survives_manual_reload", async |home| {
        let old = install(home, "restart-one");
        let hub = Hub::load(home, &Options::default()).await.unwrap();
        replace(home, "restart-two", &old);
        hub.request_reload();
        let _turn = hub.begin_turn().await;
        assert_eq!(query(&hub, "revision").await.unwrap(), "restart-one");
        assert!(hub.lifecycle_status().contains("restart required"));
        assert_eq!(hub.retired_count(), 0);
        let restarted = Hub::load(home, &Options::default()).await.unwrap();
        assert_eq!(query(&restarted, "revision").await.unwrap(), "restart-two");
    });
}
