// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;
use cm_runtime::config::Options;
use cm_runtime::state;
use cm_runtime::store::{Change, OpenOptions, Store};
use serde_json::Value;
use std::path::PathBuf;
use std::process::ExitStatus;

fn setup() -> PathBuf {
    let home = PathBuf::from(env::var_os("CM_FIXTURE_HOME").unwrap());
    fs::create_dir(env::current_exe().unwrap().with_file_name("faults-test")).unwrap();
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    let package = fixture::fixture("state-one", false);
    store.change(Change::Install(&package.archive)).unwrap();
    let helpers = extensions::package();
    extensions::install(
        &helpers,
        "broken",
        json!([
            {"id":"echo","kind":"service","resource":"broken/echo"},
            {"id":"panic-wrap","kind":"service","resource":"broken/panic"},
            {"id":"fault-test","kind":"service","resource":"broken/fault"},
            {"id":"abort-test","kind":"service","resource":"broken/abort"},
            {"id":"hang-test","kind":"service","resource":"broken/hang"}
        ]),
        "",
    );
    for file in fs::read_dir(helpers.home.join("mods")).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), home.join("mods").join(file.file_name())).unwrap();
    }
    store.change(Change::Scan).unwrap();
    state::write(&home, "example", "count", b"21").unwrap();
    home
}

fn markers(home: &Path) -> Vec<PathBuf> {
    fs::read_dir(home.join("crash"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect()
}

impl Peer {
    fn diagnostics(mut self) -> String {
        let mut stderr = self.child.0.stderr.take().unwrap();
        self.close(0);
        let mut log = String::new();
        stderr.read_to_string(&mut log).unwrap();
        eprint!("{log}");
        log
    }

    fn fail_pending(&mut self) -> Vec<Reply> {
        std::mem::take(&mut self.pending)
            .into_values()
            .map(|request| Reply {
                request,
                status: "failed".into(),
                size: 0,
            })
            .collect()
    }

    fn reap(&mut self, limit: Duration) -> (ExitStatus, bool, Vec<Reply>) {
        let deadline = Instant::now() + limit;
        let (exit, hung) = loop {
            if let Some(exit) = self.child.0.try_wait().unwrap() {
                break (exit, false);
            }
            if Instant::now() >= deadline {
                break (self.child.terminate().unwrap(), true);
            }
            thread::sleep(Duration::from_millis(10));
        };
        let failed = self.fail_pending();
        let mut affected = std::collections::BTreeSet::new();
        for b in &self.plan.extensions.bindings {
            for listener in self.listeners.at(b.point, b.resource()) {
                affected.insert(listener.owner.as_str());
            }
        }
        let reason = if hung { "timed out" } else { "exited" };
        eprintln!(
            "CM: Worker {} {reason} ({exit}). Affected mods: {}. Failed calls: {}. Check side effects before retrying.",
            self.child.0.id(),
            affected.into_iter().collect::<Vec<_>>().join(", "),
            failed.len(),
        );
        self.listeners = Listeners::default();
        (exit, hung, failed)
    }
}

#[test]
fn panic_stays_local() {
    if !inside() {
        return;
    }
    let home = setup();
    let mut peer = connect(&home, false);
    let pid = peer.child.0.id();
    peer.request("event", "broken", "panic-wrap", b"", "cancelled");
    peer.request("event", "broken", "echo", b"", "failed");
    assert_eq!(peer.echo(b"read-count"), b"21/0");
    assert_eq!(peer.child.0.id(), pid);
    assert!(peer.diagnostics().contains("broken disabled: panic in"));
    let mut next = connect(&home, false);
    assert_eq!(
        next.request("event", "broken", "echo", b"back", "ok"),
        b"back"
    );
    assert_eq!(next.echo(b"read-count"), b"21/0");
    next.close(0);
    assert!(markers(&home).is_empty());
    eprintln!("fault proof panic worker={pid} survivor=example restart=enabled");
    complete();
}

fn loss(id: &str) {
    if !inside() {
        return;
    }
    let home = setup();
    let effects = env::current_exe()
        .unwrap()
        .with_file_name("faults-test")
        .join("effects");
    let located = id == "fault-test";
    if located {
        // 从真正的私有记录构造旧数据，保留原文件的身份与访问控制。
        let mut seed = connect(&home, false);
        let fault = seed.begin("event", "broken", "fault-test", b"");
        seed.write(&fault, b"");
        let (exit, hung, failed) = seed.reap(TIMEOUT);
        assert!(!hung && !exit.success() && !effects.exists());
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].request, fault);
        drop(seed);
        let mut first = connect(&home, false);
        first.request("event", "broken", "echo", b"", "failed");
        assert_eq!(first.echo(b"read-count"), b"21/0");
        assert!(first.diagnostics().contains("cm mod enable broken"));
        let files = markers(&home);
        assert_eq!(files.len(), 1);
        let mut legacy: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
        assert_eq!(legacy["in_module"], true);
        legacy["callback"] = json!("legacy");
        legacy["in_module"] = json!(false);
        legacy["code_range"] = json!([0, 0]);
        fs::write(&files[0], legacy.to_string()).unwrap();
    }
    let mut peer = connect(&home, false);
    let pid = peer.child.0.id();
    let session = peer.open.session;
    assert_eq!(peer.echo(b"increment"), b"done");
    assert_eq!(peer.echo(b"read-count"), b"42/9");
    let held = peer.submit("example", b"hold");
    peer.settle("poll", "example", held, "pending");
    assert_eq!(
        peer.request("event", "broken", "echo", b"live", "ok"),
        b"live"
    );
    handoff::exclusive(&home);
    let data = b"worker-fault";
    let h = peer.begin("event", "broken", id, data);
    peer.write(&h, data);
    let deadline = Instant::now() + TIMEOUT;
    while !fs::metadata(&effects).is_ok_and(|file| file.len() > 0) {
        assert!(Instant::now() < deadline, "callback not entered");
        thread::sleep(Duration::from_millis(10));
    }
    let hang = id == "hang-test";
    let limit = if hang {
        Duration::from_millis(500)
    } else {
        TIMEOUT
    };
    let (exit, timed_out, failed) = peer.reap(limit);
    assert_eq!(hang, timed_out);
    assert!(!exit.success());
    assert_eof(&mut peer.child);
    assert_eq!(failed.len(), 2);
    assert_eq!(failed[0].request.handle, held);
    assert_eq!(failed[0].request.owner, "example");
    assert_eq!(failed[1].request, h);
    for reply in &failed {
        assert_eq!(reply.status, "failed");
        assert_eq!(reply.size, 0);
        assert!(!peer.resolve(&reply.request));
    }
    assert!(peer.fail_pending().is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let signal = match id {
            "fault-test" => libc::SIGSEGV,
            "abort-test" => libc::SIGABRT,
            _ => libc::SIGKILL,
        };
        assert_eq!(exit.signal(), Some(signal));
    }
    #[cfg(windows)]
    if located {
        assert_eq!(exit.code(), Some(0xc0000005u32 as i32));
    }
    drop(peer);
    assert_eq!(handoff::value(&home), "21");
    state::write(&home, "example", "count", b"21").unwrap();
    let mut next = connect(&home, false);
    assert_ne!(session, next.open.session);
    assert_eq!(next.echo(b"read-count"), b"21/0");
    assert_eq!(next.echo(b"revision"), b"state-one");
    let probe = next.begin("submit", "example", "echo", b"hold");
    assert_eq!(probe.handle, held);
    assert!(!next.resolve(&failed[0].request));
    next.send(&probe, b"hold", "queued");
    next.settle("cancel", "example", held, "cancelled");
    assert!(next.pending.is_empty());
    let status = if located { "failed" } else { "ok" };
    let answer = next.request("event", "broken", "echo", b"live", status);
    let log = next.diagnostics();
    let files = markers(&home);
    if located {
        assert!(answer.is_empty());
        assert!(log.contains("cm mod enable broken"));
        assert_eq!(files.len(), 1);
        let record: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
        assert_eq!(record["owner"], "broken");
        assert_eq!(record["callback"], "service (broken/fault-test)");
        assert_eq!(record["in_module"], true);
        assert_eq!(record["address"], 0);
        let pc = record["instruction"].as_u64().unwrap();
        let lo = record["code_range"][0].as_u64().unwrap();
        let hi = record["code_range"][1].as_u64().unwrap();
        assert!(pc != 0 && (lo..hi).contains(&pc));
        Store::open(OpenOptions {
            home: &home,
            config: &Options::default(),
        })
        .unwrap()
        .change(Change::Enable("broken"))
        .unwrap();
        assert!(markers(&home).is_empty());
        let mut restored = connect(&home, false);
        assert_eq!(
            restored.request("event", "broken", "echo", b"back", "ok"),
            b"back"
        );
        assert_eq!(restored.echo(b"read-count"), b"21/0");
        restored.close(0);
    } else {
        assert!(files.is_empty() && !log.contains("cm mod enable"));
        assert_eq!(answer, b"live");
        #[cfg(target_os = "linux")]
        if !hang {
            assert!(log.contains("Unattributed worker crash"));
        }
    }
    assert_eq!(fs::read(effects).unwrap(), b"x");
    eprintln!(
        "fault proof {id} worker={pid} parent={} failed=2 effects=1 saved=21 markers={} restored=true",
        std::process::id(),
        files.len()
    );
    complete();
}

#[test]
fn located_fault_requires_enable() {
    loss("fault-test");
}

#[test]
fn abort_has_no_owner() {
    loss("abort-test");
}

#[test]
fn hung_worker_is_reaped() {
    loss("hang-test");
}
