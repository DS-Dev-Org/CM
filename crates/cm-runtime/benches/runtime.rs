// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 每个测量进程使用同一份已编译的示例库，计时区间不含夹具编译。
#[allow(dead_code)] // 复用原生包夹具，基准自带子进程入口。
#[path = "../tests/fixture/extensions.rs"]
mod extensions;
#[path = "../tests/fixture/mod.rs"]
mod fixture;
use cm_runtime::{
    ext::content::{Attribution, MessageId, Revision},
    runtime::{Hub, Thread, Turn},
};
use fixture::{WAIT, fixture, load};
use serde_json::{Value, json};
use std::{fs, time::Instant};

fn main() {
    if std::env::var_os("CM_TEST_NATIVE_CHILD").is_none() {
        let child = fixture::clean_child(&[]);
        assert!(child.success());
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(measure());
}

async fn measure() {
    let package = fixture("normal", false);
    let size = fs::metadata(&package.archive).unwrap().len();
    let warm = load(&package).await.unwrap();
    let thread = warm.thread();
    let turn = thread.turn();
    let round_trip = || {
        turn.dispatch("example", "echo", b"ping".to_vec(), WAIT)
            .unwrap()
    };
    assert_eq!(round_trip().await.unwrap(), b"ping");
    let mut loads = Vec::new();
    let mut requests = Vec::new();
    for _ in 0..7 {
        let start = Instant::now();
        let hub = load(&package).await.unwrap();
        loads.push(start.elapsed().as_nanos());
        drop(hub);
        let start = Instant::now();
        for _ in 0..200 {
            assert_eq!(round_trip().await.unwrap(), b"ping");
        }
        requests.push(start.elapsed().as_nanos() / 200);
    }
    loads.sort_unstable();
    requests.sort_unstable();
    let manifest = package.home.parent().unwrap().join("source/mod.toml");
    let manifest: toml::Table = toml::from_str(&fs::read_to_string(manifest).unwrap()).unwrap();
    let inputs = native_inputs().await;
    println!(
        "{}",
        json!({
            "archive_bytes":size, "samples":loads.len(), "round_trips_per_sample":200,
            "load_ns":loads[loads.len()/2], "round_trip_ns":requests[requests.len()/2],
            "native_inputs": {
                "binary":manifest["binary"], "event":"input.submit", "rows":inputs,
                "run_id":std::env::var("GITHUB_RUN_ID").ok(),
                "attempt":std::env::var("GITHUB_RUN_ATTEMPT").ok(),
                "job":std::env::var("GITHUB_JOB").ok(),
            },
        })
    );
}

async fn submit(turns: &[Turn], expected: &Revision) -> u128 {
    let id = MessageId::default();
    let mut actual = Revision::new("user", &expected.original);
    let mut elapsed = 0;
    for turn in turns {
        let start = Instant::now();
        let next = turn.submit_input(&id, &actual.text).await.unwrap();
        elapsed += start.elapsed().as_nanos();
        assert_eq!(next.original, actual.text);
        assert_eq!(next.kind, "user");
        actual.text = next.text;
        actual.changes.extend(next.changes);
    }
    assert_eq!(&actual, expected);
    elapsed
}

async fn native_inputs() -> Vec<Value> {
    let library = &*fixture::NATIVE;
    // 直载每个 Hub 限 32 个包和 256 MiB 快照。给清单与注册数据各留 64 KiB。
    let width = 25.min((256 * 1024 * 1024) / (library.bytes.len() + 128 * 1024));
    let mut rows = Vec::new();
    for count in [0_usize, 1, 10, 50] {
        let mut homes = Vec::new();
        let mut groups = Vec::new();
        for start in (0..count.max(1)).step_by(width) {
            let package = extensions::package();
            let mut enabled = Vec::new();
            for i in start..(start + width).min(count) {
                let id = format!("bench-{i:02}");
                extensions::install(
                    &package,
                    &id,
                    json!([{"id":"tool-result","kind":"content_rewrite","resource":"tool_result"}]),
                    "",
                );
                enabled.push(id);
            }
            fs::write(
                package.home.join("cm-runtime.toml"),
                format!("enabled = {enabled:?}\n"),
            )
            .unwrap();
            groups.push(enabled.len());
            homes.push(package);
        }
        let mut expected = Revision::new("user", "你好世界");
        for (listeners, output) in [(0, "你好世界"), (1, "Hello world"), (3, "Hello world!!")] {
            if listeners > count {
                break;
            }
            while expected.changes.len() < listeners {
                let i = [0, count / 2, count - 1][expected.changes.len()];
                let owner = format!("bench-{i:02}");
                let id = if i == 0 { "translate" } else { "suffix" };
                extensions::install(
                    &homes[i / width],
                    &owner,
                    json!([{"id":id,"kind":"input_rewrite","resource":"input.submit"}]),
                    "",
                );
                expected.changes.push(Attribution {
                    mod_id: owner,
                    layer: "input.submit".into(),
                });
            }
            expected.text = output.into();
            let mut hubs = Vec::new();
            let start = Instant::now();
            for home in &homes {
                hubs.push(load(home).await.unwrap());
            }
            let load_ns = start.elapsed().as_nanos();
            let mut registered = 0;
            for (hub, &size) in hubs.iter().zip(&groups) {
                let ext = hub.extensions();
                assert_eq!(ext.bindings.len(), size);
                assert!(ext.bindings.iter().all(|b| b.active));
                registered += ext.at("input.submit", "input.submit").count();
            }
            assert_eq!(registered, listeners);
            let threads: Vec<_> = hubs.iter().map(Hub::thread).collect();
            let turns: Vec<_> = threads.iter().map(Thread::turn).collect();
            let first_ns = submit(&turns, &expected).await;
            let mut warm_ns = Vec::new();
            for _ in 0..100 {
                warm_ns.push(submit(&turns, &expected).await);
            }
            rows.push(json!({
                "mods":count, "mods_per_hub":groups, "listeners":listeners,
                "revision":expected, "load_ns":load_ns, "first_ns":first_ns, "warm_ns":warm_ns,
            }));
        }
    }
    rows
}
