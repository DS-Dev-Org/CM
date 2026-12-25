// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! M04 的文件状态通过独立进程和真实的包清单、租约、动态库进行验证。
#[allow(dead_code)]
mod fixture;
#[path = "fixture/managed.rs"]
mod managed;
#[path = "fixture/receipt.rs"]
mod receipt;

use cm_runtime::{
    config::Options,
    runtime::Hub,
    state::{self, Command as State},
    store::{Change, OpenOptions, Store},
};
use serde_json::json;
use std::io::{BufRead, IsTerminal, Write};
use std::{fs, path::Path, process::Stdio};

fn run(home: &Path, op: State<'_>) -> serde_json::Value {
    state::run(home, op, &Options::default()).unwrap()
}
fn install(home: &Path) -> serde_json::Value {
    let package = fixture::fixture("state-one", false);
    Store::open(OpenOptions {
        home,
        config: &Options::default(),
    })
    .unwrap()
    .change(Change::Install(&package.archive))
    .unwrap()
}
fn value(home: &Path) -> Vec<u8> {
    let row = run(home, State::Path("example"));
    fs::read(Path::new(row["path"].as_str().unwrap()).join("value")).unwrap()
}

fn checked_start(test: &str, expected: serde_json::Value) -> Option<std::path::PathBuf> {
    assert_eq!(std::thread::current().name(), Some(test));
    let is_child = std::env::var_os("CM_FIXTURE_HOME").is_some();
    assert_eq!(is_child, std::env::var_os(receipt::RECEIPT).is_some());
    if is_child {
        return managed::start(test);
    }
    let harness = managed::Harness::new();
    receipt::run(&mut harness.child(test), test, expected);
    None
}

#[test]
fn query_and_ownership() {
    let Some(home) = managed::start("query_and_ownership") else {
        return;
    };
    assert!(state::run(&home, State::Path("example"), &Options::default()).is_err());
    assert!(!home.exists());
    install(&home);
    assert!(state::write(&home, "other", "value", b"bad").is_err());
    assert!(state::write(&home, "example", "../bad", b"bad").is_err());
    assert!(state::run(&home, State::Path("other"), &Options::default()).is_err());
    let row = run(&home, State::Path("example"));
    assert_eq!(row["owner"], "example");
    assert!(Path::new(row["path"].as_str().unwrap()).starts_with(home.join("state")));
}

#[test]
fn restart_and_rollback() {
    let expected = json!([b"42", "state_ownership"]);
    let Some(home) = checked_start("restart_and_rollback", expected) else {
        return;
    };
    let options = Options::default();
    let initial = install(&home);
    state::write(&home, "example", "value", b"42").unwrap();
    let disabled = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap()
    .change(Change::Disable("example"))
    .unwrap();
    assert!(
        !run(&home, State::Path("example"))["enabled"]
            .as_bool()
            .unwrap()
    );
    assert!(disabled["state_checkpoint"].is_string());
    state::write(&home, "example", "value", b"43").unwrap();
    run(
        &home,
        State::Rollback {
            generation: initial["generation"].as_str().unwrap(),
            restore: None,
        },
    );
    assert_eq!(value(&home), b"42");
    let exe = std::env::current_exe().unwrap();
    receipt::run(
        managed::child(&exe, &home, "read_after_restart").arg("--ignored"),
        "read_after_restart",
        json!([b"42", b"restarted", "state_busy"]),
    );
    Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap()
    .change(Change::Remove("example"))
    .unwrap();
    let saved = value(&home);
    assert_eq!(saved, b"42");
    let refused = state::run(
        &home,
        State::Clean {
            id: "example",
            confirm: "other",
        },
        &options,
    )
    .unwrap_err();
    assert_eq!(refused.code, "state_ownership");
    receipt::finish(json!([saved, refused.code]));
}

#[test]
#[ignore = "child"]
fn read_after_restart() {
    let home = managed::start("read_after_restart").unwrap();
    let saved = value(&home);
    assert_eq!(saved, b"42");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        let hub = Hub::load(&home, &Options::default()).await.unwrap();
        let turn = hub.thread();
        let echo = turn
            .turn()
            .dispatch("example", "echo", b"restarted".to_vec(), fixture::WAIT)
            .unwrap()
            .await
            .unwrap();
        assert_eq!(echo, b"restarted");
        let code = Hub::load(&home, &Options::default())
            .await
            .err()
            .unwrap()
            .code;
        assert_eq!(code, "state_busy");
        receipt::finish(json!([saved, echo, code]));
    });
}

#[test]
fn rejects_skipped_or_incomplete_helper() {
    let dir = cm_test_support::TempHome::new().unwrap();
    let home = dir.path().join("profile");
    let path = dir.path().join("receipt.json");
    let exe = std::env::current_exe().unwrap();
    let empty = managed::child(&exe, &home, "read_after_restart_missing")
        .arg("--ignored")
        .env(receipt::RECEIPT, &path)
        .output()
        .unwrap();
    assert!(empty.status.success());
    assert!(String::from_utf8_lossy(&empty.stdout).contains("running 0 tests"));
    let result = json!([b"42", b"restarted", "state_busy"]);
    let expected = receipt::record(&path, "read_after_restart", result);
    let check = |ok| receipt::verify(ok, &path, &expected);
    assert_eq!(check(empty.status.success()), Err("缺少有效的断言回执"));
    for (field, value) in [
        (0usize, json!("stale")),
        (1, json!("busy_writer")),
        (2, json!([b"42", b"restarted"])),
    ] {
        let mut wrong = expected.clone();
        wrong[field] = value;
        fs::write(&path, wrong.to_string()).unwrap();
        assert_eq!(check(true), Err("用例或断言结果不符"));
    }
    fs::write(&path, expected.to_string()).unwrap();
    let failed = managed::child(&exe, &home, "read_after_restart")
        .arg("--invalid-test-option")
        .env(receipt::RECEIPT, &path)
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("invalid-test-option"));
    assert_eq!(check(failed.status.success()), Err("子进程异常退出"));
    check(true).unwrap();
}

#[test]
#[ignore = "child"]
fn lease_holder() {
    let home = managed::start("lease_holder").unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let hub = rt.block_on(Hub::load(&home, &Options::default())).unwrap();
    assert_eq!(value(&home), b"42");
    println!("lease-held");
    std::io::stdout().flush().unwrap();
    std::io::stdin().read_line(&mut String::new()).unwrap();
    drop(hub);
}

#[test]
fn stdio_lease_and_interruption() {
    let expected = json!(["state_busy", "state_busy", true, b"42"]);
    let Some(home) = checked_start("stdio_lease_and_interruption", expected) else {
        return;
    };
    install(&home);
    state::write(&home, "example", "value", b"42").unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut child = managed::child(&exe, &home, "lease_holder")
        .arg("--ignored")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|s| s.unwrap().contains("lease-held")));
    let busy = state::run(&home, State::Checkpoint, &Options::default()).unwrap_err();
    assert_eq!(busy.code, "state_busy");
    let write = state::write(&home, "example", "value", b"43").unwrap_err();
    assert_eq!(write.code, "state_busy");
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let checkpoint = run(&home, State::Checkpoint);
    let complete = checkpoint["complete"].as_bool().unwrap();
    assert!(complete);
    let saved = value(&home);
    assert_eq!(saved, b"42");
    receipt::finish(json!([busy.code, write.code, complete, saved]));
}

#[test]
fn terminal_lease() {
    let Some(home) = checked_start("terminal_lease", json!(true)) else {
        return;
    };
    install(&home);
    state::write(&home, "example", "value", b"42").unwrap();
    let python = if cfg!(windows) { "python" } else { "python3" };
    let script = std::env::current_dir()
        .unwrap()
        .join("tests/fixture/terminal.py");
    receipt::run(
        std::process::Command::new(python)
            .args(["-I", "-B"])
            .arg(script)
            .arg(std::env::current_exe().unwrap()),
        "terminal_owner",
        json!({"tty": true, "value": b"42", "writer": true}),
    );
    let checkpoint = run(&home, State::Checkpoint);
    let complete = checkpoint["complete"].as_bool().unwrap();
    assert!(complete);
    receipt::finish(json!(complete));
}

#[test]
#[ignore = "child"]
fn terminal_owner() {
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    assert!(tty);
    let home = managed::start("terminal_owner").unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let hub = rt.block_on(Hub::load(&home, &Options::default())).unwrap();
    let saved = value(&home);
    assert_eq!(saved, b"42");
    let exe = std::env::current_exe().unwrap();
    let writer = receipt::run(
        managed::child(&exe, &home, "busy_writer").arg("--ignored"),
        "busy_writer",
        json!(["state_busy", "state_busy", b"42"]),
    );
    drop(hub);
    let checked = writer.status.success();
    receipt::finish(json!({"tty": tty, "value": saved, "writer": checked}));
    println!("terminal-checked");
    std::io::stdout().flush().unwrap();
}

#[test]
#[ignore = "child"]
fn busy_writer() {
    let home = managed::start("busy_writer").unwrap();
    let write = state::write(&home, "example", "value", b"43")
        .unwrap_err()
        .code;
    assert_eq!(write, "state_busy");
    let checkpoint = state::run(&home, State::Checkpoint, &Options::default())
        .unwrap_err()
        .code;
    assert_eq!(checkpoint, "state_busy");
    let saved = value(&home);
    assert_eq!(saved, b"42");
    receipt::finish(json!([write, checkpoint, saved]));
}

#[cfg(feature = "fault-injection")]
#[test]
fn failed_write_before_rename() {
    let Some(home) = managed::start("failed_write_before_rename") else {
        return;
    };
    install(&home);
    state::write(&home, "example", "value", b"42").unwrap();
    assert!(
        cm_runtime::fail_before_rename(std::num::NonZeroUsize::MIN, || state::write(
            &home, "example", "value", b"43"
        ))
        .is_err()
    );
    assert_eq!(value(&home), b"42");
}
