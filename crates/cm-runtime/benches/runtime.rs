// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 每个测量进程使用同一份已编译的示例库，计时区间不含夹具编译。
#[path = "../tests/fixture/mod.rs"]
mod fixture;
use fixture::{WAIT, fixture, load};
use std::time::Instant;

fn main() {
    if std::env::var_os("CM_TEST_NATIVE_CHILD").is_none() {
        let child = fixture::clean_child().status().unwrap();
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
    let size = std::fs::metadata(&package.archive).unwrap().len();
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
    println!(
        "{}",
        serde_json::json!({
            "archive_bytes":size, "samples":loads.len(), "round_trips_per_sample":200,
            "load_ns":loads[loads.len()/2], "round_trip_ns":requests[requests.len()/2],
        })
    );
}
