// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod fixture;

use cm_runtime::runtime::{DispatchError, Turn};
use fixture::{WAIT, fixture, load};
use std::time::{Duration, Instant};

fn child(test: &str) -> bool {
    if std::env::var_os("CM_TEST_NATIVE_CHILD").is_some() {
        return true;
    }
    let status = fixture::clean_child()
        .args(["--exact", test, "--nocapture"])
        .status()
        .unwrap();
    assert!(status.success(), "native fixture failed: {test}");
    false
}

fn run(future: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(60), future)
                .await
                .unwrap()
        });
}

async fn echo(turn: &Turn, data: &[u8]) -> Result<Vec<u8>, DispatchError> {
    turn.dispatch("example", "echo", data.to_vec(), WAIT)?.await
}

#[test]
fn native_dispatch_and_first_completion() {
    if !child("native_dispatch_and_first_completion") {
        return;
    }
    run(async {
        let package = fixture("normal", false);
        let hub = load(&package).await.unwrap();
        std::fs::remove_file(&package.archive).unwrap();
        let thread = hub.thread();
        let turn = thread.turn();
        assert_eq!(echo(&turn, b"hello").await.unwrap(), b"hello");
        assert_eq!(echo(&turn, b"duplicate").await.unwrap(), b"first");
        assert_eq!(
            echo(&turn, b"unknown").await,
            Err(DispatchError::InvalidReply)
        );
        assert_eq!(
            echo(&turn, b"failed").await,
            Err(DispatchError::Mod(cm_abi::Status::Failed))
        );
        assert_eq!(echo(&turn, b"timer").await.unwrap(), 3_u64.to_le_bytes());
        assert_eq!(
            echo(&turn, b"background").await.unwrap(),
            1_u64.to_le_bytes()
        );
    });
}

#[test]
fn ui_keeps_running_and_nonreentrant_requests_wait_for_completion() {
    if !child("ui_keeps_running_and_nonreentrant_requests_wait_for_completion") {
        return;
    }
    run(async {
        let package = fixture("normal", false);
        let hub = load(&package).await.unwrap();
        let thread = hub.thread();
        let turn = thread.turn();
        let start = Instant::now();
        let blocked = turn
            .dispatch("example", "echo", b"sleep".to_vec(), WAIT)
            .unwrap();
        let mut redraws = 0;
        while start.elapsed() < Duration::from_millis(100) {
            tokio::time::sleep(Duration::from_millis(5)).await;
            redraws += 1;
        }
        assert!(redraws > 1);
        assert_eq!(blocked.await.unwrap(), b"sleep");
        let held = turn
            .dispatch("example", "echo", b"hold".to_vec(), WAIT)
            .unwrap();
        let mut queued = turn
            .dispatch("example", "echo", b"second".to_vec(), WAIT)
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut queued)
                .await
                .is_err()
        );
        held.cancel();
        assert_eq!(held.await, Err(DispatchError::Cancelled));
        assert_eq!(queued.await.unwrap(), b"second");
        assert_eq!(
            echo(&turn, b"cancelled").await.unwrap(),
            1_u64.to_le_bytes()
        );
        let interrupted = turn
            .dispatch("example", "echo", b"hold".to_vec(), WAIT)
            .unwrap();
        turn.cancel();
        assert_eq!(interrupted.await, Err(DispatchError::Cancelled));
        assert_eq!(
            echo(&turn, b"inactive").await,
            Err(DispatchError::Cancelled)
        );
        let sibling = thread.turn();
        assert_eq!(echo(&sibling, b"live").await.unwrap(), b"live");
        let pending = sibling
            .dispatch("example", "echo", b"hold".to_vec(), WAIT)
            .unwrap();
        thread.cancel();
        assert_eq!(pending.await, Err(DispatchError::Cancelled));
    });
}

#[test]
fn reentrant_requests_and_a_thousand_deadlines_share_workers() {
    if !child("reentrant_requests_and_a_thousand_deadlines_share_workers") {
        return;
    }
    run(async {
        let package = fixture("normal", true);
        let hub = load(&package).await.unwrap();
        let thread = hub.thread();
        let turn = thread.turn();
        let held = turn
            .dispatch("example", "echo", b"hold".to_vec(), WAIT)
            .unwrap();
        assert_eq!(echo(&turn, b"concurrent").await.unwrap(), b"concurrent");
        held.cancel();
        let before = thread_count();
        let requests: Vec<_> = (0..1000)
            .map(|_| {
                turn.dispatch(
                    "example",
                    "echo",
                    b"hold".to_vec(),
                    Duration::from_millis(300),
                )
                .unwrap()
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(thread_count() <= before + 4);
        for request in requests {
            assert_eq!(request.await, Err(DispatchError::Timeout));
        }
        assert_eq!(echo(&turn, b"live").await.unwrap(), b"live");
    });
}

#[cfg(target_os = "linux")]
fn thread_count() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

#[cfg(windows)]
fn thread_count() -> usize {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        assert_ne!(snapshot, INVALID_HANDLE_VALUE);
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut next = Thread32First(snapshot, &mut entry);
        let mut count = 0;
        while next != 0 {
            count += usize::from(entry.th32OwnerProcessID == std::process::id());
            next = Thread32Next(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        assert_ne!(count, 0);
        count
    }
}

#[test]
fn registration_and_abi_failures_never_enable_a_mod() {
    if !child("registration_and_abi_failures_never_enable_a_mod") {
        return;
    }
    run(async {
        for (mode, rule) in [
            ("wrong-abi", "^99.0"),
            ("init-fail", "status"),
            ("future-minor", "unsupported ABI"),
            ("short", "struct_size"),
            ("null-dispatch", "missing dispatch"),
            ("missing", "missing"),
            ("extra", "example__other"),
            ("invalid", "invalid"),
        ] {
            let package = fixture(mode, false);
            let error = load(&package)
                .await
                .err()
                .expect("fixture must be rejected");
            assert!(error.message.contains(rule), "{mode}: {}", error.message);
            assert_eq!(error.already_native_executed, mode != "wrong-abi");
        }
    });
}
