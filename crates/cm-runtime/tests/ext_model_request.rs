// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[path = "fixture/extensions.rs"]
mod extensions;
mod fixture;
#[path = "fixture/model_io.rs"]
mod model_io;
use cm_runtime::ext::model_request::{ModelRequest, Sample, Samples};
use cm_runtime::runtime::Turn;
use extensions::{install, package, run};
use serde_json::json;

fn budget() -> fixture::Package {
    let p = package();
    install(
        &p,
        "budget",
        json!([{"id":"budget","kind":"model_request","resource":"model.request"}]),
        "",
    );
    p
}

async fn request<'a>(
    turn: &Turn,
    scope: &Samples,
    step: &'a Sample,
) -> Result<&'a ModelRequest, String> {
    step.prepare(scope, async |sample| {
        turn.model_request(ModelRequest {
            sample,
            ..Default::default()
        })
        .await
    })
    .await
}

#[test]
fn g02a_counting_and_reentry() {
    run("g02a_counting_and_reentry", async {
        let p = budget();
        let hub = fixture::load(&p).await.unwrap();
        let thread = hub.thread();
        let turn = thread.turn();
        let scope = Samples::default();
        let first = Sample::default();
        assert_eq!(request(&turn, &scope, &first).await.unwrap().sample, 1);
        assert_eq!(request(&turn, &scope, &first).await.unwrap().sample, 1);
        let second = Sample::default();
        let why = request(&turn, &scope, &second).await.unwrap_err();
        assert!(why.contains("budget: Turn budget exhausted"), "{why}");
        assert_eq!(request(&turn, &scope, &second).await.unwrap_err(), why);
        assert_eq!(request(&turn, &scope, &first).await.unwrap().sample, 1);
    })
}

#[test]
fn g02a_scope_and_cancellation_recovery() {
    run("g02a_scope_and_cancellation_recovery", async {
        let p = budget();
        let hub = fixture::load(&p).await.unwrap();
        let thread = hub.thread();
        let first = thread.turn();
        let scope = Samples::default();
        let step = Sample::default();
        let interrupted = step.prepare(&scope, async |_| std::future::pending().await);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), interrupted)
                .await
                .is_err()
        );
        assert_eq!(request(&first, &scope, &step).await.unwrap().sample, 1);
        let later = thread.turn();
        let next = Samples::default();
        assert_eq!(
            request(&later, &next, &Sample::default())
                .await
                .unwrap()
                .sample,
            1
        );
        assert!(request(&first, &scope, &Sample::default()).await.is_err());
        first.cancel();
        assert!(
            request(&later, &next, &Sample::default())
                .await
                .unwrap_err()
                .contains("budget")
        );
        assert_eq!(
            request(&thread.turn(), &Samples::default(), &Sample::default())
                .await
                .unwrap()
                .sample,
            1
        );
    })
}

#[test]
fn g02a_plug_and_play() {
    run("g02a_plug_and_play", async {
        let p = budget();
        for enabled in [true, false, true, false] {
            let list = if enabled { "['budget']" } else { "[]" };
            std::fs::write(
                p.home.join("cm-runtime.toml"),
                format!("format_version=2\nenabled={list}\n"),
            )
            .unwrap();
            let hub = fixture::load(&p).await.unwrap();
            let owner = hub.thread();
            let result = owner
                .turn()
                .model_request(ModelRequest {
                    sample: 2,
                    ..Default::default()
                })
                .await;
            assert_eq!(result.is_err(), enabled);
        }
        for m in std::fs::read_dir(p.home.join("mods")).unwrap() {
            std::fs::remove_file(m.unwrap().path()).unwrap()
        }
        let hub = fixture::load(&p).await.unwrap();
        assert!(
            hub.extensions()
                .at("model.request", "model.request")
                .next()
                .is_none()
        );
    })
}

#[test]
fn project_request_and_terminal_budget_fixture() {
    run("project_request_and_terminal_budget_fixture", async {
        let p = budget();
        install(
            &p,
            "project",
            json!([{"id":"project","kind":"model_request","resource":"model.request"}]),
            "",
        );
        install(
            &p,
            "supplement",
            json!([{"id":"extra","kind":"model_request","resource":"model.request"}]),
            "",
        );
        let hub = fixture::load(&p).await.unwrap();
        let owner = hub.thread();
        let turn = owner.turn();
        let original = ModelRequest {
            sample: 1,
            system: "Base".into(),
            model: "default".into(),
            ..Default::default()
        };
        assert_eq!(
            turn.model_request(original.clone()).await.unwrap(),
            original
        );
        let changed = turn
            .model_request(ModelRequest {
                cwd: "/tmp/cm-io-test".into(),
                ..original
            })
            .await
            .unwrap();
        assert_eq!(changed.model, "cm-test-model");
        assert_eq!(changed.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(changed.reasoning_summary.as_deref(), Some("auto"));
        assert_eq!(
            changed.system,
            "Base\n\nProject instruction\n\nExtra instruction"
        );
        assert_eq!(changed.context, ["First segment", "Second segment"]);
        assert_eq!(changed.changes.len(), 2);
        model_io::export_io(&p);
    })
}
