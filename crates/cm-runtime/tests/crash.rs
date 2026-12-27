// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 通过独立进程中的真实动态库验证故障隔离。
#[allow(dead_code)]
mod fixture;
#[path = "fixture/managed.rs"]
mod managed;
#[path = "fixture/receipt.rs"]
mod receipt;

use serde_json::json;

#[test]
fn wrapper_panic_falls_back_for_this_session() {
    let Some(_root) = managed::start("wrapper_panic_falls_back_for_this_session") else {
        return;
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        let p = fixture::fixture("panic-wrap", false);
        let hub = fixture::load(&p).await.unwrap();
        let args = json!({"path":"original.png"});
        let call = hub.prepare_tool("view_image", args.clone()).await.unwrap();
        assert!(!call.wrapped());
        assert_eq!(call.arguments, args);
        assert!(
            call.finish(json!({"original":true}))
                .await
                .unwrap()
                .is_none()
        );
        let status = hub.lifecycle_status();
        assert!(
            status.contains("example") && status.contains("tool.wrap"),
            "{status}"
        );
        let _next = hub.begin_turn().await;
        assert!(hub.extensions().bindings.is_empty());
        assert!(hub.prepare_tool("view_image", args).await.is_ok());
        let restarted = fixture::load(&p).await.unwrap();
        assert_eq!(restarted.extensions().bindings.len(), 1);
        let entry = fixture::fixture("panic-entry", false);
        let failed = fixture::load(&entry).await.unwrap();
        assert!(failed.lifecycle_status().contains("cm_mod_entry"));
        assert!(failed.extensions().bindings.is_empty());
    });
}

#[test]
fn fault_then_two_restarts() {
    let p = fixture::fixture("fault-test", false);
    let exe = std::env::current_exe().unwrap();
    let child = |test: &str| {
        let mut command = managed::child(&exe, &p.home, test);
        command.arg("--ignored");
        command
    };
    let fault = child("run_fault").output().unwrap();
    #[cfg(windows)]
    assert_eq!(fault.status.code(), Some(0xc0000005u32 as i32), "{fault:?}");
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(fault.status.signal(), Some(libc::SIGSEGV), "{fault:?}");
    }
    assert!(
        String::from_utf8_lossy(&fault.stderr)
            .lines()
            .any(|line| line == "trigger-test-fault")
    );
    let recovered = receipt::run(
        &mut child("run_recovered"),
        "run_recovered",
        json!({"disabled": true, "hint": true}),
    );
    assert!(String::from_utf8_lossy(&recovered.stderr).contains("cm mod enable example"));
    let marker = std::fs::read_dir(p.home.join("crash"))
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.file_name().to_string_lossy().starts_with("disabled-"))
        .unwrap();
    let info: serde_json::Value =
        serde_json::from_slice(&std::fs::read(marker.path()).unwrap()).unwrap();
    assert_eq!(info["owner"], "example");
    assert_eq!(info["in_module"], true, "{info}");
    assert_eq!(info["address"], 0);
    assert_ne!(info["instruction"], 0);
    let expected = json!(b"recovered");
    receipt::run(&mut child("run_enabled"), "run_enabled", expected);
}

fn scenario(test: &str) {
    let home = managed::start(test).unwrap();
    let options = cm_runtime::config::Options::default();
    if test == "run_enabled" {
        use cm_runtime::store::{Change as Command, OpenOptions, Store};
        Store::open(OpenOptions {
            home: &home,
            config: &options,
        })
        .unwrap()
        .change(Command::Enable("example"))
        .unwrap();
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        let hub = cm_runtime::runtime::Hub::start(&home, &options)
            .await
            .unwrap();
        if test == "run_recovered" {
            let disabled = hub.extensions().bindings.is_empty();
            let hint = hub.lifecycle_status().contains("cm mod enable example");
            assert!(disabled);
            assert!(hint);
            hub.finish().await;
            receipt::finish(json!({"disabled": disabled, "hint": hint}));
            return;
        }
        let owner = hub.thread();
        let turn = owner.turn();
        let input = if test == "run_fault" {
            eprintln!("\ntrigger-test-fault");
            "trigger-test-fault"
        } else {
            "recovered"
        };
        let result = turn
            .dispatch("example", "echo", input.as_bytes().to_vec(), fixture::WAIT)
            .unwrap()
            .await
            .unwrap();
        assert_eq!(test, "run_enabled");
        assert_eq!(result, b"recovered");
        hub.finish().await;
        receipt::finish(json!(result));
    });
}
#[test]
#[ignore = "child"]
fn run_fault() {
    scenario("run_fault")
}
#[test]
#[ignore = "child"]
fn run_recovered() {
    scenario("run_recovered")
}
#[test]
#[ignore = "child"]
fn run_enabled() {
    scenario("run_enabled")
}
