// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 同一组真实 .cmod 分别由直载进程和单个共享子进程执行。仅供原型对照。
#[allow(dead_code)]
#[path = "../tests/fixture/extensions.rs"]
mod extensions;
#[allow(dead_code)]
#[path = "../tests/fixture/mod.rs"]
mod fixture;

use cm_runtime::ext::{content::MessageId, display::StreamMode};
use cm_runtime::runtime::Hub;
use cm_runtime::ui::{Buffer, Rect};
use extensions::{install, package};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::env::{self, consts};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::time::{Duration, Instant};

fn inputs() -> [Value; 6] {
    [
        json!("translate-core/translate"),
        json!("translate-core/missing"),
        json!(80),
        json!("ctrl+g"),
        json!("x".repeat(100)),
        json!({"delta":"y".repeat(100), "answer":"full answer"}),
    ]
}

fn send(mut writer: impl Write, value: &Value) {
    let data = serde_json::to_vec(value).unwrap();
    assert!((1..=65536).contains(&data.len()));
    writer
        .write_all(&(data.len() as u32).to_le_bytes())
        .unwrap();
    writer.write_all(&data).unwrap();
    writer.flush().unwrap();
}

fn receive(mut reader: impl Read) -> Value {
    let mut header = [0; 4];
    reader.read_exact(&mut header).unwrap();
    let n = u32::from_le_bytes(header) as usize;
    assert!((1..=65536).contains(&n));
    let mut data = vec![0; n];
    reader.read_exact(&mut data).unwrap();
    serde_json::from_slice(&data).unwrap()
}

async fn session(home: &Path, mut input: impl FnMut() -> Value, mut emit: impl FnMut(Value)) {
    cm_runtime::host::bind_launch("0.1.0", "0.175.0", home).unwrap();
    let hub = Hub::load(home, &Default::default()).await.unwrap();
    emit(identity());
    let owner = hub.thread();
    let turn = owner.turn();
    for expected in [[0, 255, 1].as_slice(), b"unavailable".as_slice()] {
        let target = input();
        let bytes = turn
            .dispatch(
                "consumer",
                "call",
                target.as_str().unwrap().as_bytes().to_vec(),
                fixture::WAIT,
            )
            .unwrap()
            .await
            .unwrap();
        assert_eq!(bytes, expected);
        emit(json!({"target":target, "bytes":bytes}));
    }

    let width = input().as_u64().unwrap();
    assert_eq!(width, 80);
    let frame = || {
        let area = Rect::new(0, 0, width as u16, 1);
        let mut buf = Buffer::empty(area);
        let left = hub.ui().footer(area, &mut buf, || |_| {});
        assert_eq!(left.width, 48);
        let text = buf.content.iter().map(|c| c.symbol()).collect::<String>();
        let cells: Vec<_> = buf
            .content
            .iter()
            .map(|c| (c.symbol(), format!("{:?}", c.style())))
            .collect();
        json!({"left":left.width, "text":text.trim(), "cells":cells})
    };
    async fn wait(frame: &impl Fn() -> Value, want: &str) -> Value {
        tokio::time::timeout(fixture::WAIT, async {
            loop {
                let now = frame();
                if now["text"] == want {
                    return now;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    }
    let ready = wait(&frame, "Meter ready").await;
    emit(ready.clone());
    let key = input();
    let ui = hub.ui();
    assert!(!ui.route("ctrl+g", false));
    assert!(!ui.route("ctrl+]", true));
    let start = Instant::now();
    assert!(ui.route(key.as_str().unwrap(), true));
    assert!(!ui.route("ctrl+z", true));
    assert_eq!(frame(), ready);
    assert!(start.elapsed() < Duration::from_millis(500));
    drop(ui);
    emit(json!({"routed":key, "unchanged":true}));
    emit(wait(&frame, "Meter key received").await);

    assert_eq!(
        hub.extensions().stream_mode(),
        Some(StreamMode::OriginalThenReplace)
    );
    let id = MessageId::default();
    let stream = hub.observe(id.clone());
    let marker = env::temp_dir().join("cm-first-batch");
    assert!(!marker.exists());
    let first = input();
    let start = Instant::now();
    let mut buf = [0; 4];
    for delta in first.as_str().unwrap().chars() {
        stream.push(delta.encode_utf8(&mut buf));
    }
    while !marker.is_file() {
        assert!(start.elapsed() < Duration::from_secs(1));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    emit(json!({"first":first}));
    let second = input();
    for delta in second["delta"].as_str().unwrap().chars() {
        stream.push(delta.encode_utf8(&mut buf));
    }
    let saved = turn
        .rewrite_content(&id, "assistant", second["answer"].as_str().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(saved.text, "full answer");
    assert!(start.elapsed() < Duration::from_secs(1));
    emit(json!({"second":second["delta"], "saved":saved.text}));
    stream.finish().await.unwrap();
    assert!(start.elapsed() >= Duration::from_secs(4));
    let shown = turn.display(&id, &saved).await.unwrap();
    assert_eq!(shown.text, "Batches 2: full answer");
    emit(json!({"display":shown.text, "history":saved.text}));
    hub.finish().await;
}

fn identity() -> Value {
    let exe = fs::read(env::current_exe().unwrap()).unwrap();
    json!({"pid":process::id(),"arch":consts::ARCH,"os":consts::OS,
           "exe_sha256":format!("{:x}",Sha256::digest(exe))})
}

async fn exercise(mode: &str, home: &Path) {
    let driver = identity();
    let mut replies = vec![];
    let mut times = vec![];
    let start = Instant::now();
    let mut record = |reply| {
        times.push(start.elapsed().as_micros() as u64);
        replies.push(reply);
    };
    let worker = if mode == "A" {
        let mut requests = inputs().into_iter();
        session(home, || requests.next().unwrap(), record).await;
        assert!(requests.next().is_none());
        process::id()
    } else {
        assert_eq!(mode, "B1");
        let mut child = Command::new(env::current_exe().unwrap())
            .arg("worker")
            .arg(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = child.stdout.take().unwrap();
        let mut writer = child.stdin.take().unwrap();
        record(receive(&mut reader));
        for (index, request) in inputs().iter().enumerate() {
            send(&mut writer, request);
            record(receive(&mut reader));
            if index == 3 || index == 5 {
                record(receive(&mut reader));
            }
        }
        drop(writer);
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        assert!(child.wait().unwrap().success());
        assert_ne!(child.id(), process::id());
        child.id()
    };
    let loader = replies.remove(0);
    assert_eq!(loader["pid"], worker);
    for key in ["arch", "os", "exe_sha256"] {
        assert_eq!(loader[key], driver[key]);
    }
    let report = json!({"mode":mode,"driver":driver,"loader":loader,"inputs":inputs(),
        "replies":replies,"elapsed_us":times,"key_us":times[4]-times[3],
        "history_us":times[7]-times[5],"complete_us":times[8]-times[5]});
    fs::write(
        format!("target/m118/{mode}.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
    assert!(times[4] - times[3] < 500_000);
    assert!(times[7] - times[5] < 1_000_000);
    assert!(times[8] - times[5] >= 4_000_000);
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if let [mode, home] = &args[..] {
        assert_eq!(env::var("CM_TEST_NATIVE_CHILD").unwrap(), "1");
        let home = Path::new(home);
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                if mode == "worker" {
                    session(
                        home,
                        || receive(std::io::stdin().lock()),
                        |v| send(std::io::stdout().lock(), &v),
                    )
                    .await;
                } else {
                    exercise(mode, home).await;
                }
            });
        return;
    }
    assert!(args.is_empty());
    let target = env::var("CM_TARGET").unwrap();
    assert_eq!(target.split('-').next().unwrap(), consts::ARCH);
    assert!(target.ends_with(if cfg!(windows) {
        "-pc-windows-msvc"
    } else {
        "-apple-darwin"
    }));
    let selection: Value =
        serde_json::from_slice(&fs::read("benchmarks/native/m118-selection.json").unwrap())
            .unwrap();
    let allowed =
        |v: &Value| *v == json!({"stage":"M1-18/1.3","delivery":["B1"],"package_changes":false});
    assert!(allowed(&selection));
    for mode in ["A", "B2", "C"] {
        let mut reject = selection.clone();
        reject["delivery"] = json!([mode]);
        assert!(!allowed(&reject));
        reject["delivery"] = json!(["B1", mode]);
        assert!(!allowed(&reject));
    }
    let p = package();
    install(
        &p,
        "consumer",
        json!([{"id":"call","kind":"service","resource":"consumer/start"}]),
        "[dependencies]\ntranslate-core='^1'",
    );
    install(
        &p,
        "translate-core",
        json!([{"id":"echo","kind":"service","resource":"translate-core/translate"}]),
        "",
    );
    install(
        &p,
        "meter",
        json!([
            {"id":"meter","kind":"statusbar_right","resource":"ui.slot.statusbar.right"},
            {"id":"focus","kind":"key_binding","resource":"ctrl+g","name":"meter"}
        ]),
        "",
    );
    install(
        &p,
        "slow",
        json!([{"id":"slow-display","kind":"display_rewrite","resource":"assistant","stream":"original-then-replace"}]),
        "",
    );
    fs::write(
        p.home.join("cm-runtime.toml"),
        "format_version=2\nenabled=['translate-core','consumer','meter','slow']\n",
    )
    .unwrap();
    let archives = || {
        let mut hashes = json!({});
        for file in fs::read_dir(p.home.join("mods")).unwrap() {
            let file = file.unwrap();
            if file.path().extension().is_some_and(|ext| ext == "cmod") {
                hashes[file.file_name().to_str().unwrap()] = json!(format!(
                    "{:x}",
                    Sha256::digest(fs::read(file.path()).unwrap())
                ));
            }
        }
        assert_eq!(hashes.as_object().unwrap().len(), 4);
        hashes
    };
    let original = archives();
    let [direct, shared] = ["A", "B1"].map(|mode| {
        assert!(fixture::clean_child(&[mode, p.home.to_str().unwrap()]).success());
        assert_eq!(original, archives());
        serde_json::from_slice::<Value>(&fs::read(format!("target/m118/{mode}.json")).unwrap())
            .unwrap()
    });
    assert_eq!(direct["replies"], shared["replies"]);
    assert_eq!(
        direct["driver"]["exe_sha256"],
        shared["driver"]["exe_sha256"]
    );
    let summary = json!({"source":env::var("GITHUB_SHA").unwrap(),"run":env::var("GITHUB_RUN_ID").unwrap(),
        "attempt":env::var("GITHUB_RUN_ATTEMPT").unwrap(),"target":target,"runner":env::var("RUNNER_ARCH").unwrap(),
        "archives":original,"library":fixture::NATIVE.name,"library_sha256":fixture::NATIVE.sha256,
        "selection":selection,"rejected_alone_or_mixed":["A","B2","C"],"equal":true});
    println!("{summary}");
    fs::write(
        "target/m118/result.json",
        serde_json::to_vec_pretty(&summary).unwrap(),
    )
    .unwrap();
}
