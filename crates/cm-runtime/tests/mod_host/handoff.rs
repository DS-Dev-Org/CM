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

pub(super) fn value(home: &Path) -> String {
    let info = state::run(home, state::Command::Path("example"), &Options::default()).unwrap();
    let dir = Path::new(info["path"].as_str().unwrap());
    fs::read_to_string(dir.join("count")).unwrap()
}

pub(super) fn exclusive(home: &Path) {
    let error = state::write(home, "example", "count", b"123").unwrap_err();
    assert_eq!(error.code, "state_busy");
}

fn services(peer: &mut Peer) {
    let call = |peer: &mut Peer, name: &[u8]| peer.request("event", "handoff", "call", name, "ok");
    assert_eq!(call(peer, b"fast/echo"), [0, 255, 1]);
    assert_eq!(call(peer, b"other/echo"), b"unavailable");
}

fn switch(peer: &mut Peer, store: &Store<'_>, base: &str, fail: bool) -> Value {
    let active = peer.open.generation.clone();
    let change = store.worker_change(&active).unwrap();
    let next = change.plan().sha256();
    let mut h = peer.header("handoff", "example", "echo");
    h.size = 64;
    peer.handle += 1;
    let home = peer.open.home.clone();
    let mut pending = Some(change);
    let mut receipt = Value::Null;
    let mut rollback = None;
    let status = if fail { "restored" } else { "ok" };
    peer.exchange(&h, next.as_bytes(), status, |reply, data| {
        assert_eq!(reply.request, h);
        match reply.status.as_str() {
            "released" => {
                assert_eq!(data, next.as_bytes());
                assert_eq!(value(&home), "42");
                receipt = pending.take().unwrap().commit().unwrap();
                assert_eq!(receipt["committed"], true);
                assert!(receipt["state_checkpoint"].is_string());
                ("committed", data.to_vec())
            }
            "rollback" => {
                assert!(fail && pending.is_none() && rollback.is_none());
                assert_eq!(data, active.as_bytes());
                assert_eq!(value(&home), "999");
                let failed = receipt["generation"].as_str().unwrap();
                let checkpoint = receipt["state_checkpoint"].as_str().unwrap();
                assert!(store.restore_worker(base, base, checkpoint).is_err());
                let restored = store.restore_worker(failed, base, checkpoint).unwrap();
                assert_eq!(restored["rollback_target"], base);
                assert_eq!(restored["restored_checkpoint"], checkpoint);
                assert_eq!(value(&home), "42");
                rollback = Some(restored);
                ("restored", data.to_vec())
            }
            unexpected => panic!("unexpected {unexpected}"),
        }
    });
    assert!(pending.is_none());
    assert_eq!(rollback.is_some(), fail);
    let plan = prepare(&home).unwrap().plan().clone();
    let expected = if fail { active } else { next };
    assert_eq!(plan.sha256(), expected);
    peer.listeners = read_listeners(&mut peer.child, &plan);
    peer.open.generation = expected;
    peer.plan = plan;
    peer.turn += 1;
    exclusive(&home);
    rollback.unwrap_or(receipt)
}

#[test]
fn worker_checkpoint_and_failed_handoff() {
    if !inside() {
        return;
    }
    let home = PathBuf::from(env::var_os("CM_FIXTURE_HOME").unwrap());
    let journal = env::current_exe().unwrap().with_file_name("handoff-test");
    fs::create_dir(&journal).unwrap();
    let old = fixture::fixture("state-handoff-one", false);
    let options = Options::default();
    let store = Store::open(OpenOptions {
        home: &home,
        config: &options,
    })
    .unwrap();
    let initial = store.change(Change::Install(&old.archive)).unwrap();
    let helpers = extensions::package();
    for id in ["fast", "other"] {
        extensions::install(
            &helpers,
            id,
            json!([{"id":"echo","kind":"service","resource":format!("{id}/echo")}]),
            "",
        );
    }
    extensions::install(
        &helpers,
        "handoff",
        json!([{"id":"call","kind":"service","resource":"handoff/client"}]),
        "[dependencies]\nexample='^1'\nfast='^1'",
    );
    for file in fs::read_dir(helpers.home.join("mods")).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), home.join("mods").join(file.file_name())).unwrap();
    }
    let mut current = store.change(Change::Scan).unwrap();
    let mut peer = connect(&home, false);
    let pid = peer.child.0.id();
    assert_eq!(peer.echo(b"revision"), b"state-handoff-one");
    assert_eq!(peer.echo(b"increment"), b"done");
    assert_eq!(
        current["installed"]["example"],
        initial["installed"]["example"]
    );
    for (mode, before, fail) in [
        ("state-handoff-two", "state-handoff-one", false),
        ("state-handoff-bad", "state-handoff-two", true),
    ] {
        exclusive(&home);
        services(&mut peer);
        let package = fixture::fixture(mode, false);
        let queued = store
            .change(Change::Replace {
                id: "example",
                package: &package.archive,
                from: current["installed"]["example"].as_str().unwrap(),
            })
            .unwrap();
        assert_eq!(queued["base_generation"], current["generation"]);
        assert_eq!(queued["queued"], true);
        assert_eq!(queued["committed"], false);
        assert!(store.worker_change(&"0".repeat(64)).is_err());
        assert_eq!(peer.echo(b"revision"), before.as_bytes());
        assert_eq!(
            peer.echo(b"read-count"),
            if fail { b"42/0" } else { b"42/9" }
        );
        let held = peer.submit("fast", b"hold");
        let mut stale = peer.header("event", "example", "echo");
        current = switch(
            &mut peer,
            &store,
            current["generation"].as_str().unwrap(),
            fail,
        );
        assert_eq!(pid, peer.child.0.id());
        assert!(!home.join(".cm-pending.json").exists());
        stale.handle = peer.handle;
        peer.send(&stale, &[], "rejected");
        assert!(peer.settle("wait", "fast", held, "expired").is_empty());
        assert_eq!(peer.echo(b"revision"), b"state-handoff-two");
        assert_eq!(peer.echo(b"read-count"), b"42/0");
        if !fail {
            fs::write(journal.join("release"), b"go").unwrap();
            let until = Instant::now() + TIMEOUT;
            while !journal.join("sent").exists() {
                assert!(Instant::now() < until, "old callback missing");
                thread::sleep(Duration::from_millis(5));
            }
        }
        services(&mut peer);
        assert_eq!(value(&home), "42");
        eprintln!(
            "handoff worker={pid} turn={} mode={mode} restored={fail} count=42",
            peer.turn
        );
    }
    assert_eq!(
        fs::read_to_string(journal.join("order")).unwrap(),
        "client\nstate-handoff-one\nclient\nstate-handoff-two\n"
    );
    peer.close(0);
    state::write(&home, "example", "count", b"84").unwrap();
    assert_eq!(value(&home), "84");
    complete();
}

#[test]
fn worker_respects_restart_only() {
    if !inside() {
        return;
    }
    let old = fixture::fixture("restart-one", false);
    let mut peer = connect(&old.home, false);
    let new = fixture::fixture("restart-two", false);
    fs::copy(&new.archive, &old.archive).unwrap();
    let next = prepare(&old.home).unwrap().plan().sha256();
    assert_ne!(peer.open.generation, next);
    peer.request(
        "reload",
        "example",
        "echo",
        next.as_bytes(),
        "restart_required",
    );
    assert_eq!(peer.echo(b"revision"), b"restart-one");
    peer.close(0);
    let mut restarted = connect(&old.home, false);
    assert_eq!(restarted.echo(b"revision"), b"restart-two");
    restarted.close(0);

    let p = fixture::fixture("normal", false);
    let mut peer = connect(&p.home, false);
    fs::write(
        p.home.join("cm-runtime.toml"),
        "format_version=2\nenabled=['example']\nmodules.startup.banner=false\n",
    )
    .unwrap();
    let next = prepare(&p.home).unwrap().plan().sha256();
    peer.request(
        "reload",
        "example",
        "echo",
        next.as_bytes(),
        "restart_required",
    );
    assert!(peer.plan.extensions.disabled_by("banner").is_none());
    assert_eq!(peer.echo(b"revision"), b"normal");
    peer.close(0);
    let restarted = connect(&p.home, false);
    assert!(restarted.plan.extensions.disabled_by("banner").is_some());
    restarted.close(0);
    complete();
}
