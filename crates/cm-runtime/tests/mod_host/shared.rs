// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 和 cm-codex 共用父进程入口。平台测试只替换包内的主程序。
use super::*;
use cm_runtime::config::Options;
use cm_runtime::ext::content::MessageId;
use cm_runtime::runtime::{DispatchError, Hub};
use cm_runtime::store::{Change, OpenOptions, Store};
use cm_runtime::ui::{Buffer, Rect};

fn run(test: impl Future<Output = ()>) {
    if !inside() {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async { tokio::time::timeout(TIMEOUT * 5, test).await.unwrap() });
    complete();
}

async fn echo(hub: &Hub, msg: &[u8]) -> Vec<u8> {
    let thread = hub.thread();
    let turn = thread.turn();
    turn.dispatch("example", "echo", msg.to_vec(), TIMEOUT)
        .unwrap()
        .await
        .unwrap()
}

#[test]
fn shared_instances_and_no_code() {
    run(async {
        let options = Options::default();
        let p = fixture::fixture("one", false);
        let other = fixture::fixture("two", false);
        let a = Hub::start_shared(&p.home, &options).await.unwrap();
        let b = Hub::start_shared(&other.home, &options).await.unwrap();
        let pid = a.worker_pid().unwrap();
        assert_ne!(pid, b.worker_pid().unwrap());
        assert_ne!(pid, std::process::id());
        assert_eq!(echo(&a, b"increment").await, b"done");
        assert_eq!(echo(&b, b"read-count").await, b"0/0");
        let thread = a.thread();
        let turn = thread.turn();
        let held = turn
            .dispatch("example", "echo", b"hold".to_vec(), TIMEOUT)
            .unwrap();
        turn.cancel();
        assert_eq!(held.await, Err(DispatchError::Cancelled));
        let fresh = thread.turn();
        let timed = fresh
            .dispatch(
                "example",
                "echo",
                b"hold".to_vec(),
                Duration::from_millis(50),
            )
            .unwrap();
        assert_eq!(timed.await, Err(DispatchError::Timeout));
        assert_eq!(echo(&a, b"revision").await, b"one");
        a.finish().await;
        assert!(a.worker_pid().is_none());
        assert_eq!(echo(&b, b"revision").await, b"two");
        b.finish().await;
        let config = p.home.join("cm-runtime.toml");
        fs::write(&config, "format_version=2\nenabled=[]\n").unwrap();
        let disabled = Hub::start_shared(&p.home, &options).await.unwrap();
        assert!(disabled.worker_pid().is_none());
        fs::remove_file(config).unwrap();
        fs::remove_file(&p.archive).unwrap();
        let empty = Hub::start_shared(&p.home, &options).await.unwrap();
        assert!(empty.worker_pid().is_none());
        super::super::theme::install(&p.home, "dawn");
        let theme = Hub::start_shared(&p.home, &options).await.unwrap();
        assert!(theme.worker_pid().is_none());
    });
}

async fn frame(hub: &Hub, want: &str) {
    let start = Instant::now();
    loop {
        let area = Rect::new(0, 0, 80, 1);
        let mut buffer = Buffer::empty(area);
        assert_eq!(hub.ui().footer(area, &mut buffer, || |_| {}).width, 48);
        if buffer.content[48..]
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
            .trim()
            == want
        {
            return;
        }
        assert!(start.elapsed() < fixture::WAIT);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn shared_chain_tool_and_canvas() {
    run(async {
        let p = extensions::package();
        for (id, name) in [
            ("checker", "check"),
            ("translator", "translate"),
            ("formatter", "suffix"),
        ] {
            let extra = match id {
                "translator" => "[dependencies]\nchecker='^1'",
                "formatter" => "[dependencies]\ntranslator='^1'",
                _ => "",
            };
            extensions::install(
                &p,
                id,
                json!([
                    {"id":name,"kind":"input_rewrite","resource":"input.submit"},
                    {"id":"count","kind":"service","resource":format!("{id}/count")}
                ]),
                extra,
            );
        }
        extensions::install(
            &p,
            "meter",
            json!([
                {"id":"meter","kind":"statusbar_right","resource":"ui.slot.statusbar.right"},
                {"id":"focus","kind":"key_binding","resource":"ctrl+g","name":"meter"}
            ]),
            "",
        );
        extensions::install(
            &p,
            "reader",
            json!([
                {"id":"read-file","kind":"tool_around","resource":"read"}
            ]),
            "",
        );
        extensions::install(
            &p,
            "panicker",
            json!([{"id":"panic-wrap","kind":"tool_around","resource":"view_image"}]),
            "",
        );
        let hub = Hub::start_shared(&p.home, &Options::default())
            .await
            .unwrap();
        let pid = hub.worker_pid().unwrap();
        let thread = hub.thread();
        let turn = thread.turn();
        let id = MessageId::default();
        let revision = turn.submit_input(&id, "你好世界").await.unwrap();
        assert_eq!(revision.text, "Hello world!");
        assert_eq!(
            revision.label(),
            "input.submit · translator, input.submit · formatter"
        );
        assert!(turn.submit_input(&id, "reject").await.is_err());
        assert_eq!(
            turn.submit_input(&id, "timed").await.unwrap().text,
            "Hello world!"
        );
        let call = hub
            .prepare_tool("read", json!({"path":"unapproved.txt"}))
            .await
            .unwrap();
        assert!(call.result.is_none());
        assert_eq!(call.arguments, json!({"path":"approved.txt"}));
        let result = call.finish(json!("parent result")).await.unwrap();
        assert_eq!(
            result.unwrap_or(json!("parent result")),
            json!("parent result")
        );
        frame(&hub, "Meter ready").await;
        assert!(hub.ui().route("ctrl+g", true));
        frame(&hub, "Meter key received").await;
        let call = hub.prepare_tool("view_image", json!({})).await.unwrap();
        assert!(!call.wrapped() && call.result.is_none());
        drop(call);
        let message = "panicker disabled: panic in tool.wrap";
        assert!(hub.lifecycle_status().contains(message));
        assert_eq!(hub.worker_pid(), Some(pid));
        super::super::theme::install(&p.home, "dawn");
        hub.request_reload();
        drop(hub.begin_turn().await);
        assert_ne!(hub.worker_pid().unwrap(), pid, "{}", hub.lifecycle_status());
        assert!(!hub.extensions().active("panicker", "panic-wrap"));
        assert!(hub.lifecycle_status().contains(message));
        hub.finish().await;
    });
}

#[cfg(target_os = "macos")]
fn reject_wrong_generation(home: &Path, file: &str) {
    use sha2::{Digest, Sha256};

    let prepared = prepare(home).unwrap();
    let plan = prepared.plan();
    let (mut child, package) = super::super::launch(plan, false).unwrap();
    let mut hello = package.greeting();
    hello[3] = cm_runtime::runtime::SHARED_VERSION;
    assert_eq!(hello[3], 4);
    let open = Open {
        session: session(),
        home: home.into(),
        generation: "0".repeat(64),
    };
    let input = child.0.stdin.as_mut().unwrap();
    input.write_all(&hello).unwrap();
    input.write_all(&open.session).unwrap();
    wire::write(input, &open).unwrap();
    let options = serde_json::to_vec(&Options::default()).unwrap();
    wire::write(input, &options.len()).unwrap();
    input.write_all(&options).unwrap();
    input.flush().unwrap();
    let reply: ([u8; 16], u32, String, String) = wire::read(child.0.stdout.as_mut().unwrap())
        .unwrap()
        .unwrap();
    let slots: toml::Table = toml::from_str(file).unwrap();
    let slot = slots["api_key"]["keyring"].as_str().unwrap();
    let expected = json!({"translate":{"api_key":slot}});
    let plan_hash = Sha256::digest(cm_runtime::plan::lock::canonical(plan));
    let slot_hash = Sha256::digest(serde_json::to_vec(&expected).unwrap());
    assert!(reply.0 == open.session && reply.1 == child.0.id());
    assert!(reply.2 == format!("{plan_hash:x}") && reply.3 == format!("{slot_hash:x}"));
    let input = child.0.stdin.as_mut().unwrap();
    wire::write(input, &1).unwrap();
    input.write_all(b"x").unwrap();
    wire::write(input, &0).unwrap();
    assert_eq!(child.finish(TIMEOUT).code(), Some(1));
    assert_eof(&mut child);
}

#[cfg(target_os = "macos")]
#[test]
fn shared_keychain_settings() {
    use cm_runtime::store::Inspect;

    struct Clear<'a>(&'a Store<'a>);
    impl Drop for Clear<'_> {
        fn drop(&mut self) {
            let _ = self
                .0
                .config(Some("translate"), Some(("api_key", "")), true);
        }
    }

    run(async {
        let home = std::path::PathBuf::from(env::var_os("CM_FIXTURE_HOME").unwrap());
        let options = Options::default();
        let fixture = extensions::management();
        let archive = fs::read_dir(fixture.home.join("mods"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let store = Store::open(OpenOptions {
            home: &home,
            config: &options,
        })
        .unwrap();
        store.change(Change::Install(&archive)).unwrap();
        let hub = Hub::start_shared(&home, &options).await.unwrap();
        let query = || async {
            let thread = hub.thread();
            let turn = thread.turn();
            let data = turn
                .dispatch("translate", "settings", b"{}".to_vec(), TIMEOUT)
                .unwrap()
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&data).unwrap()["message"].clone()
        };
        let turn = hub.begin_turn().await;
        let before = hub.worker_pid().unwrap();
        assert!(query().await == "CM-SETTINGS-fr-false");
        let value = "cm-only-fixture-key";
        let clear = Clear(&store);
        let panel = store
            .config(Some("translate"), Some(("api_key", value)), true)
            .unwrap();
        let doctor = store.inspect(Inspect::Doctor).unwrap();
        let file = fs::read_to_string(home.join("secrets/translate.toml")).unwrap();
        let hidden = panel["translate"]["api_key"]["value"] == "<redacted>"
            && doctor["secret_storage"]["translate"]["api_key"] == "macOS Keychain"
            && !panel.to_string().contains(value)
            && !doctor.to_string().contains(value)
            && !file.contains(value);
        reject_wrong_generation(&home, &file);
        let unchanged = hub.worker_pid() == Some(before) && query().await == "CM-SETTINGS-fr-false";
        drop(turn);
        let turn = hub.begin_turn().await;
        let replaced = hub.worker_pid().is_some_and(|id| id != before);
        let updated = replaced && query().await == "CM-SETTINGS-fr-true";
        drop(clear);
        assert!(hidden, "public projection or storage");
        assert!(unchanged, "active turn");
        assert!(updated, "new worker configuration");
        drop(turn);
        let last = hub.begin_turn().await;
        assert!(query().await == "CM-SETTINGS-fr-false");
        drop(last);
        let cleaned = fs::read_to_string(home.join("secrets/translate.toml")).unwrap();
        assert!(!cleaned.contains("keyring"));
        hub.finish().await;
        assert!(hub.worker_pid().is_none());
    });
}

#[test]
fn shared_checkpoint_and_rollback() {
    run(async {
        let home = std::path::PathBuf::from(env::var_os("CM_FIXTURE_HOME").unwrap());
        fs::create_dir(env::current_exe().unwrap().with_file_name("handoff-test")).unwrap();
        let first = fixture::fixture("state-handoff-one", false);
        let opts = Options::default();
        let store = Store::open(OpenOptions {
            home: &home,
            config: &opts,
        })
        .unwrap();
        let mut active = store.change(Change::Install(&first.archive)).unwrap();
        let hub = Hub::start_shared(&home, &opts).await.unwrap();
        assert_eq!(echo(&hub, b"increment").await, b"done");
        for (mode, fail) in [("state-handoff-two", false), ("state-handoff-bad", true)] {
            let thread = hub.thread();
            let stale = thread.turn();
            let pid = hub.worker_pid().unwrap();
            let lease = hub.begin_turn().await;
            let next = fixture::fixture(mode, false);
            let queued = store
                .change(Change::Replace {
                    id: "example",
                    package: &next.archive,
                    from: active["installed"]["example"].as_str().unwrap(),
                })
                .unwrap();
            assert_eq!(queued["queued"], true);
            assert_eq!(hub.worker_pid(), Some(pid));
            drop(lease);
            let _boundary = hub.begin_turn().await;
            assert_ne!(hub.worker_pid(), Some(pid), "{}", hub.lifecycle_status());
            assert!(
                stale
                    .dispatch("example", "echo", b"increment".to_vec(), TIMEOUT)
                    .is_err()
            );
            assert_eq!(echo(&hub, b"revision").await, b"state-handoff-two");
            assert_eq!(echo(&hub, b"read-count").await, b"42/0");
            assert_eq!(hub.lifecycle_status().contains("checkpoint restored"), fail);
            let manifest = prepare(&home).unwrap();
            active["installed"]["example"] =
                json!(manifest.plan().mods["example"].content_tree_sha256);
        }
        hub.finish().await;
        cm_runtime::state::write(&home, "example", "count", b"84").unwrap();
    });
}
