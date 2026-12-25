// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod fixture;
#[path = "checks/frames.rs"]
mod frames;
#[path = "checks/security.rs"]
mod security;

use cm_runtime::runtime::{DispatchError, Turn};
use fixture::{WAIT, fixture, load};
use std::time::{Duration, Instant};

fn child(test: &str) -> bool {
    if std::env::var_os("CM_TEST_NATIVE_CHILD").is_some() {
        return true;
    }
    let status = fixture::clean_child(&["--exact", test, "--nocapture"]);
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
fn composition_resolves_order_conflicts_cycles_and_disabled_mods() {
    if !child("composition_resolves_order_conflicts_cycles_and_disabled_mods") {
        return;
    }
    run(async {
        let package = fixture("normal", false);
        let source = package.home.parent().unwrap().join("data");
        std::fs::create_dir(&source).unwrap();
        let install = |id: &str, declaration: &str| {
            let manifest = format!(
                r#"format_version = 4
id = "{id}"
version = "1.0.0"
kind = "sdk"
cm_api = "^1.0"
{declaration}
[compat]
abi_major = 1
abi_minor_min = 0
abi_minor_max = 0
host_api_min = "0.0.0"
required_capabilities = []
[provenance]
repository = "https://example.org/test"
revision = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
license = "MIT"
release_notes = "Composition test"
"#
            );
            std::fs::write(source.join("mod.toml"), manifest).unwrap();
            let (name, data) = cm_runtime::pack_cmod(&source).unwrap();
            std::fs::write(package.home.join("mods").join(name), data).unwrap();
        };
        install("alpha", "dependencies = [{id='example',version='^1'}]");
        let plan = cm_runtime::plan::prepare(&package.home).unwrap();
        assert_eq!(plan.plan().initialization_order, ["example", "alpha"]);
        let hub = load(&package).await.unwrap();
        let thread = hub.thread();
        assert_eq!(echo(&thread.turn(), b"ready").await.unwrap(), b"ready");
        drop(hub);

        install("alpha", "conflicts = ['example']");
        let conflict = load(&package).await.err().expect("conflict");
        assert_eq!(conflict.code, "declared_conflict");
        assert!(!conflict.already_native_executed);
        install("alpha", "dependencies = [{id='beta',version='^1'}]");
        install("beta", "dependencies = [{id='alpha',version='^1'}]");
        let cycle = load(&package).await.err().expect("cycle");
        assert_eq!(cycle.code, "dependency_cycle");
        assert!(!cycle.already_native_executed);
        assert!(cycle.to_string().contains("alpha") && cycle.to_string().contains("beta"));

        let selection = package.home.join("cm-runtime.toml");
        std::fs::write(&selection, "format_version = 2\nenabled = ['example']\n").unwrap();
        let active = load(&package).await.unwrap();
        let thread = active.thread();
        assert_eq!(echo(&thread.turn(), b"active").await.unwrap(), b"active");
        std::fs::write(selection, "format_version = 2\nenabled = []\n").unwrap();
        let empty = load(&package).await.unwrap();
        let thread = empty.thread();
        assert_eq!(
            echo(&thread.turn(), b"off").await,
            Err(DispatchError::UnknownTarget)
        );
    });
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
        assert_eq!(
            echo(&turn, b"bad-view").await,
            Err(DispatchError::InvalidReply)
        );
        assert_eq!(
            echo(&turn, b"mod-cancelled").await,
            Err(DispatchError::Mod(cm_abi::Status::Cancelled))
        );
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
fn late_completion_and_cancelled_queue_entries_do_not_affect_the_next_turn() {
    if !child("late_completion_and_cancelled_queue_entries_do_not_affect_the_next_turn") {
        return;
    }
    run(async {
        let package = fixture("normal", false);
        let hub = load(&package).await.unwrap();
        let thread = hub.thread();
        let turn = thread.turn();
        let slow = turn
            .dispatch(
                "example",
                "echo",
                b"slow".to_vec(),
                Duration::from_millis(150),
            )
            .unwrap();
        let queued = turn
            .dispatch("example", "echo", b"hold".to_vec(), WAIT)
            .unwrap();
        queued.cancel();
        assert_eq!(queued.await, Err(DispatchError::Cancelled));
        assert_eq!(slow.await, Err(DispatchError::Timeout));
        let fresh = thread.turn();
        assert_eq!(echo(&fresh, b"live").await.unwrap(), b"live");
        assert_eq!(
            echo(&fresh, b"cancelled").await.unwrap(),
            1_u64.to_le_bytes()
        );
        let held = turn
            .dispatch("example", "echo", b"hold".to_vec(), WAIT)
            .unwrap();
        drop(turn);
        assert_eq!(held.await, Err(DispatchError::Cancelled));
        assert_eq!(echo(&fresh, b"after-drop").await.unwrap(), b"after-drop");
        let pending = fresh
            .dispatch("example", "echo", b"hold".to_vec(), WAIT)
            .unwrap();
        drop(hub);
        assert_eq!(pending.await, Err(DispatchError::Cancelled));
        assert_eq!(echo(&fresh, b"closed").await, Err(DispatchError::Cancelled));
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
            .dispatch(
                "example",
                "echo",
                b"sleep".to_vec(),
                Duration::from_secs(20),
            )
            .unwrap();
        // 按帧调度，避免多次相对等待累积延迟。错过的帧不能补计为重绘。
        let frame = Duration::from_millis(20);
        let mut timer = tokio::time::interval_at((start + frame).into(), frame);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut redraws = 0;
        while start.elapsed() < Duration::from_secs(9) {
            timer.tick().await;
            redraws += 1;
        }
        assert!(
            redraws > 100,
            "UI loop stalled while the mod was busy: {redraws} redraws"
        );
        assert_eq!(blocked.await.unwrap(), b"sleep");
        assert!(start.elapsed() >= Duration::from_secs(10));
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
        let during = thread_count();
        assert!(
            during <= before + 4,
            "thread count grew from {before} to {during}"
        );
        eprintln!("1000 pending requests: {before} threads before, {during} during execution");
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

#[cfg(target_os = "macos")]
fn thread_count() -> usize {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    assert_eq!(read, size);
    usize::try_from(unsafe { info.assume_init() }.pti_threadnum).unwrap()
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
