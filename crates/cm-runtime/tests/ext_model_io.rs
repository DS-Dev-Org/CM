// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[path = "fixture/extensions.rs"]
mod extensions;
mod fixture;
#[path = "fixture/model_io.rs"]
mod model_io;
use cm_runtime::ext::{
    content::{MessageId, Revision},
    display::StreamMode,
};
use extensions::{install, package, run};
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn translation_preserves_history_and_attributes_both_layers() {
    run(
        "translation_preserves_history_and_attributes_both_layers",
        async {
            let p = package();
            install(
                &p,
                "translator",
                json!([
                    {"id":"edit","kind":"input_edit","resource":"alt+u"},
                    {"id":"translate","kind":"input_rewrite","resource":"input.submit"},
                    {"id":"translate-display","kind":"display_rewrite","resource":"assistant","stream":"placeholder"}
                ]),
                "",
            );
            install(
                &p,
                "writer",
                json!([
                    {"id":"suffix","kind":"input_rewrite","resource":"input.submit"},
                    {"id":"history","kind":"content_rewrite","resource":"assistant","stream":"original-then-replace"},
                    {"id":"tool-args","kind":"content_rewrite","resource":"tool_call"},
                    {"id":"tool-result","kind":"content_rewrite","resource":"tool_result"}
                ]),
                "",
            );
            let hub = fixture::load(&p).await.unwrap();
            assert_eq!(
                hub.extensions().stream_mode(),
                Some(StreamMode::Placeholder)
            );
            let owner = hub.thread();
            let turn = owner.turn();
            let id = MessageId::default();
            assert_eq!(
                turn.edit_input("alt+u", "draft").await.unwrap().text,
                "Revised"
            );
            assert_eq!(
                turn.edit_input("ctrl+u", "draft").await.unwrap().text,
                "draft"
            );
            let submitted = turn
                .rewrite_content(&id, "user", "你好世界", None)
                .await
                .unwrap();
            assert_eq!(submitted.text, "Hello world!");
            assert_eq!(submitted.original, "你好世界");
            assert_eq!(
                submitted.label(),
                "input.submit · translator, input.submit · writer"
            );
            for (kind, original, expected) in [
                ("tool_call", "{}", "{\"name\":\"Jamie\"}"),
                ("tool_result", "result", "Recorded output"),
                ("assistant", "answer", "Recorded answer"),
            ] {
                let r = turn
                    .rewrite_content(&id, kind, original, Some("echo"))
                    .await
                    .unwrap();
                let restored: Revision =
                    serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
                assert_eq!(restored.original, original);
                assert_eq!(restored.text, expected);
                assert_eq!(restored.label(), "content.rewrite · writer");
            }
            let answer = Revision::new("assistant", "English answer");
            let shown = turn.display(&id, &answer).await.unwrap();
            assert_eq!(shown.text, "中文回复");
            assert_eq!(shown.label(), "display.rewrite · translator");
            assert_eq!(answer, Revision::new("assistant", "English answer"));
            model_io::export_io(&p);
        },
    )
}

#[test]
fn slow_mod_receives_batches_without_blocking_output_or_history() {
    run(
        "slow_mod_receives_batches_without_blocking_output_or_history",
        async {
            let p = package();
            install(
                &p,
                "slow",
                json!([{"id":"slow-display","kind":"display_rewrite","resource":"assistant","stream":"original-then-replace"}]),
                "",
            );
            let hub = fixture::load(&p).await.unwrap();
            assert_eq!(
                hub.extensions().stream_mode(),
                Some(StreamMode::OriginalThenReplace)
            );
            let id = MessageId::default();
            let owner = hub.thread();
            let turn = owner.turn();
            let stream = hub.observe(id.clone());
            let first_batch = std::env::temp_dir().join("cm-first-batch");
            assert!(!first_batch.exists());
            let start = Instant::now();
            for _ in 0..100 {
                stream.push("x");
            }
            // 计时器可能在同一轮唤醒。等真实回调接收第一批，等待也计入原有的一秒预算。
            while !first_batch.is_file() {
                assert!(
                    start.elapsed() < Duration::from_secs(1),
                    "first batch did not start"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            for _ in 0..100 {
                stream.push("y");
            }
            let saved = turn
                .rewrite_content(&id, "assistant", "full answer", None)
                .await
                .unwrap();
            assert!(start.elapsed() < Duration::from_secs(1));
            stream.finish().await.unwrap();
            assert!(start.elapsed() >= Duration::from_secs(4));
            let shown = turn.display(&id, &saved).await.unwrap();
            assert_eq!(shown.text, "Batches 2: full answer");
            assert_eq!(saved.text, "full answer");
        },
    )
}

#[test]
fn invalid_shortcuts_and_missing_stream_modes_are_rejected() {
    run(
        "invalid_shortcuts_and_missing_stream_modes_are_rejected",
        async {
            for (kind, resource) in [
                ("input_edit", "alt+enter"),
                ("display_rewrite", "assistant"),
                ("content_rewrite", "assistant"),
                ("display_rewrite", "system"),
            ] {
                let p = package();
                install(
                    &p,
                    "invalid",
                    json!([{"id":"edit","kind":kind,"resource":resource}]),
                    "",
                );
                let error = fixture::load(&p).await.err().unwrap();
                assert!(!error.already_native_executed);
            }
        },
    )
}
