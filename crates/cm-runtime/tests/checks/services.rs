// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 父进程只发送测试输入并核对回执。原生调用和状态栏都在子进程的 Hub 内。
use super::{install, managed, package, run, status_contributions, wait_for_status};
use crate::fixture::WAIT;
use cm_runtime::config::Options;
use cm_runtime::runtime::{DispatchError, Hub, Turn};
use serde_json::json;
use std::io::{self, BufRead, BufReader, Read, Write, stdin, stdout};
use std::process::{ChildStdin, ChildStdout, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const TEST: &str = "services::native_service_lifecycle";
const BLOCK: Duration = Duration::from_secs(10);
const LIMIT: usize = 1024;

fn send(mut writer: impl Write, bytes: &[u8]) {
    assert!(bytes.len() <= 32);
    writer.write_all(&[bytes.len() as u8]).unwrap();
    writer.write_all(bytes).unwrap();
    writer.flush().unwrap();
}

fn receive(mut reader: impl Read) -> Vec<u8> {
    let mut len = [0];
    reader.read_exact(&mut len).unwrap();
    assert!(len[0] <= 32);
    let mut bytes = vec![0; usize::from(len[0])];
    reader.read_exact(&mut bytes).unwrap();
    bytes
}

fn exchange(mut input: ChildStdin, output: ChildStdout) {
    let mut replies = BufReader::new(output.take(4096));
    // 跳过 libtest 的开场文本，子进程在队列满后写入一个空包。
    replies.skip_until(0).unwrap();
    let cases: &[(&[u8], &[u8])] = &[
        (b"fast/echo", b"\x00\xff\x01"),
        (b"slow/echo", b"unavailable"),
        (b"timer", &3_u64.to_le_bytes()),
        (b"ctrl+g", b"Meter key received"),
        (b"cancel", b"cancelled"),
        (b"duplicate", b"first"),
        (b"read-count", b"0/0"),
        (b"cancelled", &1_u64.to_le_bytes()),
    ];
    for &(request, expected) in cases {
        send(&mut input, request);
        assert_eq!(receive(&mut replies), expected, "request {request:?}");
    }
    drop(input);
    io::copy(&mut replies, &mut io::sink()).unwrap();
}

#[test]
fn native_service_lifecycle() {
    if std::env::var_os("CM_TEST_NATIVE_CHILD").is_some() {
        let home = managed::start(TEST).unwrap();
        run(TEST, async {
            let hub = Hub::load(&home, &Options::default()).await.unwrap();
            exercise(&hub).await;
            hub.finish().await;
        });
        return;
    }

    assert_eq!(thread::current().name(), Some(TEST));
    let p = package();
    for (id, extra) in [("slow", ""), ("fast", "reentrant=true")] {
        install(
            &p,
            id,
            json!([{"id":"echo","kind":"service","resource":format!("{id}/echo")}]),
            extra,
        );
    }
    install(
        &p,
        "client",
        json!([
            {"id":"call","kind":"service","resource":"client/start"},
            {"id":"echo","kind":"service","resource":"client/echo"}
        ]),
        "[dependencies]\nfast='^1'",
    );
    install(&p, "meter", status_contributions(), "");

    let exe = std::env::current_exe().unwrap();
    let mut child = managed::child(&exe, &p.home, TEST)
        .env("CM_TEST_NATIVE_CHILD", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let status = thread::scope(|scope| {
        scope.spawn(move || exchange(input, output));
        let start = Instant::now();
        while start.elapsed() < WAIT * 15 {
            match child.try_wait() {
                Ok(Some(status)) => return status,
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
        let _ = child.kill();
        child.wait().unwrap();
        panic!("service child stalled or could not be polled");
    });
    assert!(status.success(), "{status}");
}

async fn reply(turn: &Turn, owner: &str, target: &str) {
    let input = receive(stdin());
    let request = turn.dispatch(owner, target, input, WAIT).unwrap();
    send(stdout(), &request.await.unwrap());
}

async fn exercise(hub: &Hub) {
    wait_for_status(hub, "Meter ready").await;
    let thread = hub.thread();
    let turn = thread.turn();
    let serial = turn
        .dispatch("client", "echo", b"hold".to_vec(), WAIT * 5)
        .unwrap();
    let held = turn
        .dispatch("fast", "echo", b"hold".to_vec(), WAIT * 5)
        .unwrap();
    let start = Instant::now();
    let blocked = turn
        .dispatch("slow", "echo", b"sleep".to_vec(), WAIT * 5)
        .unwrap();
    let queued = thread.turn();
    let increment = |timeout| queued.dispatch("slow", "echo", b"increment".to_vec(), timeout);
    let pending: Vec<_> = (0..LIMIT - 2)
        .map(|_| increment(WAIT * 5).unwrap())
        .collect();
    let timed = increment(Duration::from_secs(3)).unwrap();
    assert!(matches!(increment(WAIT), Err(DispatchError::Busy)));
    send(stdout(), &[]);
    let mut call = turn
        .dispatch("client", "call", receive(stdin()), WAIT * 5)
        .unwrap();
    assert_eq!(timed.await, Err(DispatchError::Timeout));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut call)
            .await
            .is_err()
    );

    // client 必须先取消 hold，fast 在同样的 hold 未完成时就能响应。
    let interaction = Instant::now();
    serial.cancel();
    assert_eq!(serial.await, Err(DispatchError::Cancelled));
    send(stdout(), &call.await.unwrap());
    reply(&turn, "client", "call").await;
    reply(&turn, "fast", "echo").await;
    let key = receive(stdin());
    assert!(hub.ui().route(std::str::from_utf8(&key).unwrap(), true));
    let frame = wait_for_status(hub, "Meter key received").await;
    send(stdout(), frame.as_bytes());

    assert_eq!(receive(stdin()), b"cancel");
    queued.cancel();
    for request in pending {
        assert_eq!(request.await, Err(DispatchError::Cancelled));
    }
    assert!(matches!(increment(WAIT), Err(DispatchError::Cancelled)));
    held.cancel();
    assert_eq!(held.await, Err(DispatchError::Cancelled));
    send(stdout(), b"cancelled");
    let recovered = turn
        .dispatch("slow", "echo", receive(stdin()), WAIT * 5)
        .unwrap();
    // 交互结束早于最早唤醒时刻，交互开始离实际返回也不足十秒。
    assert!(start.elapsed() < BLOCK);
    assert_eq!(blocked.await.unwrap(), b"sleep");
    assert!(start.elapsed() >= BLOCK);
    assert!(interaction.elapsed() < BLOCK);
    send(stdout(), &recovered.await.unwrap());
    reply(&turn, "slow", "echo").await;
    reply(&turn, "fast", "echo").await;
}
