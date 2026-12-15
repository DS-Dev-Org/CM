// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! M04 的文件状态通过独立进程和真实的包清单、租约、动态库进行验证。
#[allow(dead_code)]
mod fixture;
#[path = "fixture/managed.rs"]
mod managed;

use cm_runtime::{
    config::Options,
    runtime::Hub,
    state::{self, Command as State},
    store::{Change, OpenOptions, Store},
};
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
    let Some(home) = managed::start("restart_and_rollback") else {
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
    assert!(
        managed::child(&exe, &home, "read_after_restart")
            .arg("--ignored")
            .status()
            .unwrap()
            .success()
    );
    Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap()
    .change(Change::Remove("example"))
    .unwrap();
    assert_eq!(value(&home), b"42");
    assert!(
        state::run(
            &home,
            State::Clean {
                id: "example",
                confirm: "other"
            },
            &options
        )
        .is_err()
    );
}

#[test]
#[ignore = "child"]
fn read_after_restart() {
    let home = managed::start("read_after_restart").unwrap();
    assert_eq!(value(&home), b"42");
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
        assert_eq!(
            Hub::load(&home, &Options::default())
                .await
                .err()
                .unwrap()
                .code,
            "state_busy"
        );
    });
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
    let Some(home) = managed::start("stdio_lease_and_interruption") else {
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
    assert!(state::write(&home, "example", "value", b"43").is_err());
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(run(&home, State::Checkpoint)["complete"], true);
    assert_eq!(value(&home), b"42");
}

#[test]
fn terminal_lease() {
    let Some(home) = managed::start("terminal_lease") else {
        return;
    };
    install(&home);
    state::write(&home, "example", "value", b"42").unwrap();
    let python = if cfg!(windows) { "python" } else { "python3" };
    let status = std::process::Command::new(python)
        .args(["-I", "-B"])
        .arg(
            std::env::current_dir()
                .unwrap()
                .join("tests/fixture/terminal.py"),
        )
        .arg(std::env::current_exe().unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(run(&home, State::Checkpoint)["complete"], true);
}

#[test]
#[ignore = "child"]
fn terminal_owner() {
    assert!(std::io::stdin().is_terminal() && std::io::stdout().is_terminal());
    let home = managed::start("terminal_owner").unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let hub = rt.block_on(Hub::load(&home, &Options::default())).unwrap();
    assert_eq!(value(&home), b"42");
    let exe = std::env::current_exe().unwrap();
    let check = managed::child(&exe, &home, "busy_writer")
        .arg("--ignored")
        .output()
        .unwrap();
    assert!(check.status.success(), "{check:?}");
    drop(hub);
    println!("terminal-checked");
    std::io::stdout().flush().unwrap();
}

#[test]
#[ignore = "child"]
fn busy_writer() {
    let home = managed::start("busy_writer").unwrap();
    assert_eq!(
        state::write(&home, "example", "value", b"43")
            .unwrap_err()
            .code,
        "state_busy"
    );
    assert_eq!(
        state::run(&home, State::Checkpoint, &Options::default())
            .unwrap_err()
            .code,
        "state_busy"
    );
    assert_eq!(value(&home), b"42");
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
