// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 仅供隔离原型。原生函数表、请求和作用域全部留在子进程。
#[path = "../fixture/extensions.rs"]
mod extensions;
#[path = "../fixture/managed.rs"]
mod managed;
#[path = "frames/row.rs"]
mod row;

use crate::fixture::{WAIT, fixture};
use cm_runtime::{config, plan, runtime::Hub};
use std::io::{self, Read, Write};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};
use std::{env, path::Path, thread};

const TEST: &str = "frames::bounded_native_frames";
const MODE: &str = "bounded-frames-v1";
const SLOT: &str = "ui.statusbar.replace";
const MAX_BATCH: usize = 64 * 1024;

struct Peer<'a> {
    worker: u32,
    generation: &'a str,
    bindings: &'a plan::Extensions,
}

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Header<'a> {
    version: u8,
    kind: &'a str,
    worker: u32,
    generation: &'a str,
    scope: [u32; 2],
    handle: u64,
    owner: &'a str,
    contribution: &'a str,
    point: &'a str,
    resource: &'a str,
    size: u64,
}

impl Peer<'_> {
    fn header(&self, kind: &'static str, handle: u64) -> Header<'_> {
        let mut active = if kind == "row" {
            self.bindings.at(SLOT, SLOT)
        } else {
            self.bindings.at("tool.add", "example__echo")
        };
        let binding = active.next().unwrap();
        assert!(active.next().is_none());
        Header {
            version: 1,
            kind,
            worker: self.worker,
            generation: self.generation,
            scope: [1, 1], // 本夹具只在一个线程的一轮内发送请求。
            handle,
            owner: &binding.owner,
            contribution: &binding.contribution.id,
            point: binding.point,
            resource: if kind == "resource" {
                "mode.txt"
            } else {
                binding.resource()
            },
            size: 0,
        }
    }
}

const FAULTS: [fn(&mut Header<'_>); 13] = [
    |h| h.size += 1,
    |h| h.size = cm_abi::MAX_RESOURCE_BYTES + 1,
    |h| h.version += 1,
    |h| h.kind = "reply",
    |h| h.handle = 0,
    |h| h.handle += 1,
    |h| h.generation = "0000000000000000000000000000000000000000000000000000000000000000",
    |h| h.worker = 0,
    |h| h.scope[1] += 1,
    |h| h.owner = "foreign",
    |h| h.contribution = "foreign",
    |h| h.point = "service",
    |h| h.resource = "other",
];

impl Header<'_> {
    fn send(mut self, out: &mut Vec<u8>, data: &[u8], malformed: bool) {
        self.size = data.len() as u64;
        assert!(self.size <= cm_abi::MAX_RESOURCE_BYTES);
        let mut emit = |header: Self| {
            let prefix = serde_json::to_vec(&header).unwrap();
            let len = u16::try_from(prefix.len() + 1 + data.len()).unwrap();
            assert!(out.len() + 2 + usize::from(len) <= MAX_BATCH);
            out.extend(len.to_le_bytes());
            out.extend(prefix);
            out.push(b'\n');
            out.extend(data);
        };
        if malformed {
            for fault in FAULTS {
                let mut bad = self;
                fault(&mut bad);
                emit(bad);
            }
        } else {
            emit(self);
        }
    }

    fn receive<'a>(mut self, input: &mut &'a [u8]) -> Option<&'a [u8]> {
        // 外层记录隔开各次注入。内层只接受本端按有效绑定重建的完整头。
        let record = outer_record(input).ok()?;
        let end = record.iter().take(1024).position(|&byte| byte == b'\n')? + 1;
        let (prefix, body) = record.split_at(end);
        let header: Header<'_> = serde_json::from_slice(prefix).ok()?;
        self.size = body.len() as u64;
        if header.size > cm_abi::MAX_RESOURCE_BYTES || header != self {
            return None;
        }
        Some(body)
    }
}

fn outer_record<'a>(input: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let eof = io::ErrorKind::UnexpectedEof;
    let bytes = *input;
    let (size, rest) = bytes.split_first_chunk().ok_or(eof)?;
    let len = usize::from(u16::from_le_bytes(*size));
    let (record, rest) = rest.split_at_checked(len).ok_or(eof)?;
    *input = rest;
    Ok(record)
}

fn batch(pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut bounded = pipe.take(MAX_BATCH as u64 + 1);
    bounded.read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BATCH {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // 在派发首条消息前排除尾部截断。
    let mut input = bytes.as_slice();
    while !input.is_empty() {
        outer_record(&mut input)?;
    }
    Ok(bytes)
}

#[test]
fn truncated_outer_records_never_publish_a_partial_batch() {
    fn publish(pipe: impl Read, received: &mut Vec<u8>) -> io::Result<()> {
        let bytes = batch(pipe)?;
        let mut input = bytes.as_slice();
        while !input.is_empty() {
            received.extend_from_slice(outer_record(&mut input)?);
        }
        Ok(())
    }

    let record = b"\x02\x00ok".as_slice();
    let mut received = Vec::new();
    publish(record, &mut received).unwrap();
    assert_eq!(received, b"ok");
    for cut in 1..record.len() {
        let pipe = record.chain(&record[..cut]);
        let error = publish(pipe, &mut received).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(received, b"ok");
    }
}

#[test]
fn batch_limit_reads_at_most_one_extra_byte() {
    let mut full = vec![0; 64 * 1024];
    let size = u16::try_from(full.len() - 2).unwrap();
    full[..2].copy_from_slice(&size.to_le_bytes());
    assert_eq!(batch(full.as_slice()).unwrap(), full);
    for tail in [b"!".as_slice(), b"!unread"] {
        let mut rest = tail;
        let error = batch(full.as_slice().chain(&mut rest)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(rest, &tail[1..]);
    }
}

async fn worker(home: &Path) {
    let input = batch(io::stdin()).unwrap();
    let mut input = input.as_slice();
    let generation = plan::prepare(home).unwrap().plan().sha256();
    let hub = Hub::load(home, &config::Options::default()).await.unwrap();
    let bindings = hub.extensions();
    let peer = Peer {
        worker: std::process::id(),
        generation: &generation,
        bindings: &bindings,
    };
    let thread = hub.thread();
    let turn = thread.turn();
    let mut output = Vec::new();
    let mut handle = 1;
    let mut rejected = 0;
    while !input.is_empty() {
        let request = peer.header("event", handle);
        let before = input.len();
        let data = request.receive(&mut input);
        assert!(input.len() < before, "truncated outer record");
        let Some(data) = data else {
            rejected += 1;
            continue;
        };
        let reply = turn
            .dispatch(request.owner, request.contribution, data.to_vec(), WAIT)
            .unwrap()
            .await
            .unwrap();
        if data == b"revision" {
            let resource = peer.header("resource", handle);
            resource.send(&mut output, &reply, true);
            resource.send(&mut output, &reply, false);
        } else {
            let response = peer.header("reply", handle);
            response.send(&mut output, &reply, false);
        }
        handle += 1;
    }
    assert_eq!(handle, 6);
    assert_eq!(rejected, FAULTS.len() + 1);
    let prior = row::styled();
    peer.header("row", handle).send(&mut output, &prior, false);
    let cells = row::native(&hub).await;
    let canvas = peer.header("row", handle + 1);
    canvas.send(&mut output, &cells, true);
    canvas.send(&mut output, &cells, false);
    drop(turn);
    drop(thread);
    hub.finish().await;
    io::stderr().write_all(&output).unwrap();
}

fn reap(mut child: Child) {
    let deadline = Instant::now() + Duration::from_secs(75);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                assert!(status.success(), "worker exited with {status}");
                return;
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                let status = child.wait();
                panic!("worker timeout or wait failure: {result:?}, reaped: {status:?}");
            }
        }
    }
}

#[test]
fn bounded_native_frames() {
    assert_eq!(thread::current().name(), Some(TEST));
    if env::var_os("CM_FIXTURE_HOME").is_some() {
        assert!(env::var_os("CM_TEST_NATIVE_CHILD").is_some());
        let home = managed::start(TEST).unwrap();
        extensions::run(TEST, worker(&home));
        return;
    }
    let package = fixture(MODE, false);
    extensions::install(
        &package,
        "meter",
        serde_json::json!([{"id":"meter","kind":"statusbar_replace","resource":SLOT}]),
        "",
    );
    let prepared = plan::prepare(&package.home).unwrap();
    let generation = prepared.plan().sha256();
    let mut child = managed::child(&env::current_exe().unwrap(), &package.home, TEST)
        .env("CM_TEST_NATIVE_CHILD", "1")
        .env_remove("CM_LOG")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let peer = Peer {
        worker: child.id(),
        generation: &generation,
        bindings: &prepared.plan().extensions,
    };
    let mut input = child.stdin.take().unwrap();
    let output = child.stderr.take().unwrap();
    let replies = thread::scope(|scope| {
        scope.spawn(move || reap(child));
        let mut requests = Vec::new();
        let first = peer.header("event", 1);
        first.send(&mut requests, b"increment", true);
        first.send(&mut requests, b"read-count", false);
        // 已经收到 read-count 的句柄不得再次触发写操作。
        first.send(&mut requests, b"increment", false);
        for (handle, data) in [
            (2, b"read-count".as_slice()),
            (3, b"increment"),
            (4, b"read-count"),
            (5, b"revision"),
        ] {
            let request = peer.header("event", handle);
            request.send(&mut requests, data, false);
        }
        input.write_all(&requests).unwrap();
        drop(input);
        batch(output).unwrap()
    });
    let mut input = replies.as_slice();
    for (handle, expected) in [
        (1, b"0/0".as_slice()),
        (2, b"0/0"),
        (3, b"done"),
        (4, b"42/9"),
    ] {
        let reply = peer.header("reply", handle).receive(&mut input);
        assert_eq!(reply, Some(expected));
    }
    let resource = peer.header("resource", 5);
    let mut received: Vec<&[u8]> = Vec::new();
    for _ in FAULTS {
        received.extend(resource.receive(&mut input));
    }
    assert!(received.is_empty());
    received.extend(resource.receive(&mut input));
    assert_eq!(received, [MODE.as_bytes()]);
    row::check(peer.header("row", 6), &mut input);
    assert!(input.is_empty());
}
