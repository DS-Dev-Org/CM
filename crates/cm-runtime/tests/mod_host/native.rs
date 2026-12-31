// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 包内测试父进程只读计划、路由有界消息并检查回执，不能加载原生 mod。
#[path = "events.rs"]
mod events;
#[path = "faults.rs"]
mod faults;
#[path = "handoff.rs"]
mod handoff;
#[cfg(feature = "shared-host")]
#[path = "shared.rs"]
mod shared;

use super::wire::{self, Header, Listeners, Open, Reply};
use super::{
    Package, Process, TIMEOUT, assert_eof, complete, extensions, fixture, packaged_test, receive,
    session, spawn,
};
use cm_runtime::plan::{RuntimePlan, prepare};
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

fn inside() -> bool {
    if env::var_os("CM_FIXTURE_HOME").is_some() {
        return true;
    }
    packaged_test(thread::current().name().unwrap());
    false
}

struct Peer {
    child: Process,
    open: Open,
    plan: RuntimePlan,
    turn: u64,
    handle: u64,
    timers: u32,
    listeners: Listeners,
    frames: [usize; 2],
    pending: std::collections::BTreeMap<u64, Header>,
}

fn connect(home: &Path, wrong: bool) -> Peer {
    connect_with_timeout(home, wrong, TIMEOUT)
}

fn connect_with_timeout(home: &Path, wrong: bool, timeout: Duration) -> Peer {
    let plan = prepare(home).unwrap().plan().clone();
    let (mut child, pkg) = super::launch(&plan, false).unwrap();
    let session = session();
    let generation = if wrong { "f".repeat(64) } else { plan.sha256() };
    let open = Open {
        session,
        home: home.into(),
        generation,
    };
    let mut header = pkg.greeting();
    header[3] = 2;
    let input = child.0.stdin.as_mut().unwrap();
    input.write_all(&header).unwrap();
    input.write_all(&session).unwrap();
    wire::write(input, &open).unwrap();
    let listeners = if wrong {
        Listeners::default()
    } else {
        receive(&mut child, session, timeout);
        read_listeners(&mut child, &plan)
    };
    Peer {
        listeners,
        frames: [0; 2],
        pending: Default::default(),
        child,
        open,
        plan,
        turn: 1,
        handle: 1,
        timers: 0,
    }
}

fn read_listeners(child: &mut Process, plan: &RuntimePlan) -> Listeners {
    let mask: Vec<bool> = wire::read(child.0.stdout.as_mut().unwrap())
        .unwrap()
        .unwrap();
    Listeners::new(plan, &mask).unwrap()
}

impl Peer {
    fn reload(&mut self, owner: &str, id: &str) {
        let plan = prepare(&self.open.home).unwrap().plan().clone();
        let generation = plan.sha256();
        assert_ne!(generation, self.open.generation);
        self.request("reload", owner, id, generation.as_bytes(), "ok");
        self.listeners = read_listeners(&mut self.child, &plan);
        self.open.generation = generation;
        self.plan = plan;
        self.turn += 1;
    }

    fn header(&self, op: &str, owner: &str, id: &str) -> Header {
        let m = &self.plan.mods[owner];
        Header {
            session: self.open.session,
            generation: self.open.generation.clone(),
            version: 2,
            worker: self.child.0.id(),
            turn: self.turn,
            handle: self.handle,
            op: op.into(),
            owner: owner.into(),
            contribution: id.into(),
            payload: m.payload_sha256.clone().unwrap(),
            manifest: m.manifest_sha256.clone(),
            size: 0,
        }
    }

    fn write(&mut self, h: &Header, bytes: &[u8]) {
        let input = self.child.0.stdin.as_mut().unwrap();
        wire::write(input, h).unwrap();
        input.write_all(bytes).unwrap();
        input.flush().unwrap();
        self.frames[0] += 1;
    }

    fn exchange(
        &mut self,
        h: &Header,
        bytes: &[u8],
        want: &str,
        mut callback: impl FnMut(&Reply, &[u8]) -> (&'static str, Vec<u8>),
    ) -> Vec<u8> {
        self.write(h, bytes);
        let input = self.child.0.stdin.as_mut().unwrap();
        let output = self.child.0.stdout.as_mut().unwrap();
        loop {
            let mut reply: Reply = wire::read(output)
                .unwrap()
                .expect("worker closed reply pipe");
            let data = wire::body(output, reply.size).unwrap();
            self.frames[1] += 1;
            if !matches!(
                reply.status.as_str(),
                "timer" | "original" | "released" | "rollback"
            ) {
                assert_eq!(reply.request, *h);
                assert_eq!(reply.status, want, "{} {} {}", h.op, h.owner, h.handle);
                return data;
            }
            let (status, answer) = callback(&reply, &data);
            reply.status = status.into();
            reply.size = answer.len() as u64;
            wire::write(input, &reply).unwrap();
            input.write_all(&answer).unwrap();
            input.flush().unwrap();
            self.frames[0] += 1;
        }
    }

    fn send(&mut self, h: &Header, bytes: &[u8], want: &str) -> Vec<u8> {
        let mut timers = self.timers;
        let data = self.exchange(h, bytes, want, |reply, data| {
            assert_eq!(reply.request, *h);
            assert_eq!(reply.status, "timer");
            assert_eq!(h.owner, "fast");
            assert_eq!(h.contribution, "echo");
            assert_eq!(bytes, b"timer");
            assert_eq!(data.len(), 16);
            let timer = u64::from_le_bytes(data[..8].try_into().unwrap());
            let millis = u64::from_le_bytes(data[8..].try_into().unwrap());
            assert_eq!((timer, millis), (100 + u64::from(timers), 10));
            timers += 1;
            thread::sleep(Duration::from_millis(millis));
            ("fired", timer.to_le_bytes().to_vec())
        });
        self.timers = timers;
        data
    }

    fn begin(&mut self, op: &str, owner: &str, id: &str, data: &[u8]) -> Header {
        let mut h = self.header(op, owner, id);
        h.size = data.len() as u64;
        self.handle += 1;
        assert!(self.pending.insert(h.handle, h.clone()).is_none());
        h
    }

    fn resolve(&mut self, h: &Header) -> bool {
        if self.pending.get(&h.handle) != Some(h) {
            return false;
        }
        self.pending.remove(&h.handle);
        true
    }

    fn request(&mut self, op: &str, owner: &str, id: &str, data: &[u8], status: &str) -> Vec<u8> {
        let h = self.begin(op, owner, id, data);
        let reply = self.send(&h, data, status);
        if status != "queued" {
            assert!(self.resolve(&h));
        }
        if matches!(op, "wait" | "cancel" | "poll") && status != "pending" {
            self.pending
                .remove(&u64::from_le_bytes(data.try_into().unwrap()));
        }
        reply
    }

    fn echo(&mut self, data: &[u8]) -> Vec<u8> {
        self.request("event", "example", "echo", data, "ok")
    }

    fn close(mut self, code: i32) {
        assert_eq!(self.child.finish(TIMEOUT).code(), Some(code));
        assert_eof(&mut self.child);
    }
}

#[test]
fn worker_waits_for_successful_dependencies() {
    if !inside() {
        return;
    }
    let exe = env::current_exe().unwrap();
    let root = exe.with_file_name("ready-test");
    for case in ["success", "entry-error", "mismatch", "load-error", "cycle"] {
        fs::create_dir(&root).unwrap();
        fs::write(root.join("case"), case).unwrap();
        let p = extensions::package();
        let order = ["alpha", "bravo", "charlie", "delta"];
        for id in order {
            let extra = match id {
                "bravo" | "charlie" => "[dependencies]\nalpha='^1'",
                "alpha" if case == "cycle" => "[dependencies]\nbravo='^1'",
                _ => "",
            };
            extensions::install(
                &p,
                id,
                json!([{"id":"echo","kind":"service","resource":format!("{id}/echo")}]),
                extra,
            );
        }
        if case == "cycle" {
            let error = prepare(&p.home).err().expect("cycle accepted");
            assert_eq!(error.code, "dependency_cycle");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        } else {
            let mut peer = connect(&p.home, false);
            assert_eq!(peer.plan.initialization_order, order);
            assert!(root.join("alpha").exists() && root.join("delta").exists());
            assert_eq!(root.join("loaded").exists(), case == "success");
            for id in ["bravo", "charlie"] {
                assert_eq!(root.join(id).exists(), case == "success");
            }
            for id in order {
                let live = case == "success" || id == "delta";
                let status = if live { "ok" } else { "failed" };
                let data = peer.request("event", id, "echo", b"read-count", status);
                if live {
                    assert_eq!(data, b"0/0");
                } else {
                    assert!(data.is_empty());
                }
            }
            let mut pipe = peer.child.0.stderr.take().unwrap();
            peer.close(0);
            let mut log = String::new();
            pipe.read_to_string(&mut log).unwrap();
            if case != "success" {
                let stage = if case == "load-error" {
                    "on_load"
                } else {
                    "registration"
                };
                assert!(log.contains(&format!("alpha disabled: {stage}")), "{log}");
                for id in ["bravo", "charlie"] {
                    assert!(log.contains(&format!("{id} disabled: dependency alpha")));
                }
            }
        }
        fs::remove_dir_all(&root).unwrap();
    }
    complete();
}

#[test]
fn packaged_native_instances() {
    if !inside() {
        return;
    }
    let one = fixture::fixture("one", false);
    let two = fixture::fixture("two", false);
    let mut a = connect(&one.home, false);
    let mut b = connect(&two.home, false);
    assert_ne!(a.child.0.id(), b.child.0.id());
    assert_ne!(a.open.session, b.open.session);
    assert_ne!(a.open.generation, b.open.generation);
    assert_eq!(a.echo(b"increment"), b"done");
    assert_eq!(b.echo(b"read-count"), b"0/0");
    let mut foreign = a.header("event", "example", "echo");
    foreign.session = b.open.session;
    a.send(&foreign, &[], "rejected");
    assert_eq!(a.echo(b"read-count"), b"42/9");
    a.close(0);
    assert_eq!(b.echo(b"revision"), b"two");
    b.close(0);
    connect(&one.home, true).close(1);
    complete();
}

#[test]
fn incomplete_handshake_expires() {
    if !inside() {
        return;
    }
    let pkg = Package::read(None).unwrap();
    let mut worker = spawn(&pkg.worker);
    let mut held = worker.0.stdin.take().unwrap();
    held.write_all(b"CM").unwrap();
    let start = Instant::now();
    assert_eq!(worker.finish(Duration::from_secs(40)).code(), Some(2));
    assert!(start.elapsed() >= Duration::from_secs(14));
    drop(held);
    assert_eof(&mut worker);
    complete();
}

#[test]
fn bounded_events_resources_and_reload() {
    if !inside() {
        return;
    }
    let p = fixture::fixture("one", false);
    let mut peer = connect(&p.home, false);
    let clean = peer.header("event", "example", "echo");
    let faults: [fn(&mut Header); 10] = [
        |h| h.version = 9,
        |h| h.worker = 0,
        |h| h.generation.clear(),
        |h| h.handle = 0,
        |h| h.handle += 1,
        |h| h.turn += 1,
        |h| h.owner = "other".into(),
        |h| h.contribution.clear(),
        |h| h.manifest.clear(),
        |h| h.payload.clear(),
    ];
    for fault in faults {
        let mut bad = clean.clone();
        fault(&mut bad);
        peer.send(&bad, &[], "rejected");
    }
    assert_eq!(peer.echo(b"read-count"), b"0/0");
    peer.send(&clean, &[], "rejected");
    let full = vec![0x5a; cm_abi::MAX_RESOURCE_BYTES as usize];
    assert_eq!(peer.echo(&full), full);
    assert_eq!(
        peer.request("resource", "example", "echo", &[], "ok"),
        b"one"
    );
    let old = peer.header("event", "example", "echo");
    let replacement = fixture::fixture("two", false);
    fs::copy(&replacement.archive, &p.archive).unwrap();
    peer.reload("example", "echo");
    let mut stale = old;
    stale.handle = peer.handle;
    peer.send(&stale, &[], "rejected");
    assert_eq!(
        peer.request("resource", "example", "echo", &[], "ok"),
        b"two"
    );
    peer.close(0);
    complete();
}

#[test]
fn pipes_fail_closed() {
    if !inside() {
        return;
    }
    let p = fixture::fixture("one", false);
    for cut in 0..4 {
        let mut peer = connect(&p.home, false);
        let mut h = peer.header("event", "example", "echo");
        let input = peer.child.0.stdin.as_mut().unwrap();
        match cut {
            0 => input.write_all(&[10]).unwrap(),
            1 => input.write_all(&[6, 0, b'{']).unwrap(),
            2 => {
                h.size = 8;
                wire::write(input, &h).unwrap();
                input.write_all(b"half").unwrap();
            }
            _ => {
                h.size = cm_abi::MAX_RESOURCE_BYTES + 1;
                wire::write(input, &h).unwrap();
            }
        }
        peer.close(1);
    }
    complete();
}

impl Peer {
    fn submit(&mut self, owner: &str, body: &[u8]) -> u64 {
        let id = self.handle;
        self.request("submit", owner, "echo", body, "queued");
        id
    }
    fn settle(&mut self, op: &str, owner: &str, id: u64, want: &str) -> Vec<u8> {
        self.request(op, owner, "echo", &id.to_le_bytes(), want)
    }
    fn frame(&mut self, want: &str) {
        let at = Instant::now();
        loop {
            let data = self.request("frame", "meter", "meter", &[], "ok");
            let cells: Vec<(String, String, String, u16)> = serde_json::from_slice(&data).unwrap();
            assert_eq!(cells.len(), 32);
            let text = cells.into_iter().map(|c| c.0).collect::<String>();
            if text.trim() == want {
                return;
            }
            assert!(at.elapsed() < fixture::WAIT, "frame {text:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn services_continue_during_native_block() {
    if !inside() {
        return;
    }
    let p = extensions::package();
    for (id, extra) in [("slow", ""), ("fast", "reentrant=true")] {
        extensions::install(
            &p,
            id,
            json!([{"id":"echo","kind":"service","resource":format!("{id}/echo")}]),
            extra,
        );
    }
    extensions::install(
        &p,
        "client",
        json!([
            {"id":"call","kind":"service","resource":"client/start"},
            {"id":"echo","kind":"service","resource":"client/echo"}
        ]),
        "[dependencies]\nfast='^1'",
    );
    extensions::install(
        &p,
        "meter",
        json!([
            {"id":"meter","kind":"statusbar_right","resource":"ui.slot.statusbar.right"},
            {"id":"focus","kind":"key_binding","resource":"ctrl+g","name":"meter"}
        ]),
        "",
    );
    let mut peer = connect(&p.home, false);
    peer.frame("Meter ready");
    let serial = peer.submit("client", b"hold");
    let held = peer.submit("fast", b"hold");
    let start = Instant::now();
    let blocked = peer.submit("slow", b"sleep");
    let queued: Vec<_> = (0..1022)
        .map(|_| peer.submit("slow", b"increment"))
        .collect();
    let timed = peer.handle;
    peer.request("short", "slow", "echo", b"increment", "queued");
    peer.request("submit", "slow", "echo", b"increment", "busy");
    let nested = peer.handle;
    peer.request("submit", "client", "call", b"fast/echo", "queued");
    peer.settle("wait", "slow", timed, "timeout");
    peer.request("poll", "client", "call", &nested.to_le_bytes(), "pending");
    let interaction = Instant::now();
    peer.settle("cancel", "client", serial, "cancelled");
    assert_eq!(
        peer.request("wait", "client", "call", &nested.to_le_bytes(), "ok"),
        b"\x00\xff\x01"
    );
    assert_eq!(
        peer.request("event", "client", "call", b"slow/echo", "ok"),
        b"unavailable"
    );
    assert_eq!(
        peer.request("event", "fast", "echo", b"timer", "ok"),
        3_u64.to_le_bytes()
    );
    assert_eq!(peer.timers, 3);
    let key = Instant::now();
    peer.request("key", "meter", "focus", b"ctrl+g", "ok");
    assert!(key.elapsed() < Duration::from_millis(500));
    peer.frame("Meter key received");
    for item in queued {
        peer.settle("cancel", "slow", item, "cancelled");
    }
    peer.settle("cancel", "fast", held, "cancelled");
    peer.settle("wait", "fast", held, "expired");
    let once = peer.submit("slow", b"duplicate");
    let active = start.elapsed();
    assert!(active < Duration::from_secs(10));
    assert_eq!(peer.settle("wait", "slow", blocked, "ok"), b"sleep");
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_secs(10));
    assert!(interaction.elapsed() < Duration::from_secs(10));
    assert_eq!(peer.settle("wait", "slow", once, "ok"), b"first");
    peer.settle("wait", "slow", once, "expired");
    assert_eq!(
        peer.request("event", "slow", "echo", b"read-count", "ok"),
        b"0/0"
    );
    assert_eq!(
        peer.request("event", "fast", "echo", b"cancelled", "ok"),
        1_u64.to_le_bytes()
    );
    peer.close(0);
    complete();
}

#[test]
fn lost_parent_releases_worker() {
    if !inside() {
        return;
    }
    if let Some(home) = env::var_os("CM_TEST_ORPHAN") {
        let home = Path::new(&home);
        cm_runtime::host::bind_launch("0.1.0", "0.175.0", home).unwrap();
        let mut peer = connect(home, false);
        assert_eq!(peer.echo(b"revision"), b"one");
        eprintln!("connected {}", peer.child.0.id());
        std::io::stdin().read_exact(&mut [0]).unwrap();
        panic!("expected termination");
    }

    let p = fixture::fixture("one", false);
    let mut parent = Process(
        Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "native::lost_parent_releases_worker",
                "--nocapture",
            ])
            .env("CM_TEST_ORPHAN", &p.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // 只有工作程序仍持有诊断管道。必须等它在父进程被终止后完成卸载并关闭管道。
    let pipe = parent.0.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(pipe.take(4096)).lines() {
            tx.send(line.unwrap()).unwrap();
        }
    });
    let receipt = rx.recv_timeout(TIMEOUT).unwrap();
    let pid: u32 = receipt.strip_prefix("connected ").unwrap().parse().unwrap();
    assert_ne!(pid, parent.0.id());
    parent.0.kill().unwrap();
    assert!(!parent.0.wait().unwrap().success());
    assert_eq!(
        rx.recv_timeout(TIMEOUT).unwrap(),
        format!("cm-mod-host closed {pid}")
    );
    assert_eq!(
        rx.recv_timeout(TIMEOUT),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    reader.join().unwrap();
    complete();
}

#[test]
fn package_changes_before_launch_are_rejected() {
    if !inside() {
        return;
    }
    let p = fixture::fixture("one", false);
    let plan = prepare(&p.home).unwrap();
    let pin = env::var("CM_FIXTURE_INVENTORY_SHA256").unwrap();
    let expected = Some((&plan.plan().host, pin.as_str()));
    let package = Package::read(expected).unwrap();
    let root = package.worker.parent().unwrap().parent().unwrap();
    let members = [
        root.join("dependency-inventory.json"),
        package.worker.clone(),
        #[cfg(target_env = "musl")]
        root.join("bin").join(cm_runtime::package::MUSL_LOADER),
        #[cfg(target_env = "musl")]
        root.join("bin/libgcc_s.so.1"),
    ];
    for path in &members {
        let saved = path.with_extension("original");
        fs::rename(path, &saved).unwrap();
        let leaf = path.file_name().unwrap().to_str().unwrap();
        let decoy = p.home.join("mods").join(leaf);
        fs::copy(&saved, &decoy).unwrap();
        let missing = Package::read(expected).unwrap_err();
        let error = missing.downcast_ref::<cm_runtime::LoadError>().unwrap();
        assert!(!error.already_native_executed && error.message.contains(leaf));
        fs::remove_file(decoy).unwrap();
        fs::write(path, b"replaced").unwrap();
        let replaced = Package::read(expected).unwrap_err();
        let error = replaced.downcast_ref::<cm_runtime::LoadError>().unwrap();
        assert!(!error.already_native_executed && error.message.contains(leaf));
        fs::remove_file(path).unwrap();
        fs::rename(saved, path).unwrap();
        Package::read(expected).unwrap();
    }
    connect(&p.home, false).close(0);
    complete();
}

#[test]
fn worker_rejects_loader_overrides_and_ignores_path() {
    if !inside() {
        return;
    }
    if let Ok(probe) = env::var("CM_TEST_LOADER_PROBE") {
        if probe == "PATH" {
            let home = env::current_dir().unwrap();
            cm_runtime::host::bind_launch("0.1.0", "0.175.0", &home).unwrap();
            let mut peer = connect(&home, false);
            assert_eq!(peer.echo(b"revision"), b"one");
            peer.close(0);
        } else {
            let rejected = Package::read(None).unwrap_err();
            let error = rejected.downcast_ref::<cm_runtime::LoadError>().unwrap();
            assert_eq!(error.rule, cm_runtime::LoadRule::Environment);
            assert!(!error.already_native_executed && error.message.contains(&probe));
            assert!(!error.to_string().contains("private-loader-value"));
            assert!(!error.json().to_string().contains("private-loader-value"));
        }
        complete();
        return;
    }

    let p = fixture::fixture("one", false);
    let pkg = Package::read(None).unwrap();
    assert!(pkg.worker.is_absolute());
    let decoys = [
        pkg.worker.file_name().unwrap().to_str().unwrap(),
        #[cfg(target_env = "musl")]
        cm_runtime::package::MUSL_LOADER,
        #[cfg(target_env = "musl")]
        "libgcc_s.so.1",
    ];
    for name in decoys {
        fs::write(p.home.join(name), b"invalid substitute").unwrap();
    }
    let current = thread::current();
    let name = current.name().unwrap();
    for probe in ["PATH", "LD_PRELOAD", "LD_AUDIT", "LD_LIBRARY_PATH"] {
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args(["--exact", name, "--nocapture"])
            .env("CM_TEST_LOADER_PROBE", probe)
            .env("PATH", &p.home)
            .current_dir(&p.home)
            .stdout(Stdio::piped());
        if probe != "PATH" {
            cmd.env(probe, "private-loader-value").stderr(Stdio::null());
        }
        let mut child = Process(cmd.spawn().unwrap());
        let receipt = format!("cm-mod-host {name} {}", child.0.id());
        assert!(child.finish(TIMEOUT).success(), "{probe}");
        let mut text = String::new();
        child
            .0
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text.lines().filter(|s| *s == receipt).count(), 1, "{probe}");
    }
    complete();
}
