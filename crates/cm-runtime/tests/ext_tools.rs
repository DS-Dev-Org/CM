// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[path = "fixture/extensions.rs"]
mod extensions;
mod fixture;
use cm_runtime::{
    config::Options,
    plan,
    runtime::Hub,
    store::{Inspect, OpenOptions, Store},
};
use extensions::{install, package, run};
use serde_json::{Value, json};
use std::fs;

fn tools() -> Value {
    json!([
        {"id":"greet","kind":"tool","resource":"greet","description":"Say hello to someone.",
         "parameters":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false},
         "output_schema":{"type":"object","properties":{"message":{"type":"string"}}}},
        {"id":"disable","kind":"tool_disable","resource":"web_search"},
        {"id":"parallel","kind":"tool_schedule","resource":"tool.schedule"},
        {"id":"wrap","kind":"tool_around","resource":"apply_patch"},
        {"id":"cancel","kind":"tool_around","resource":"shell"},
        {"id":"replace","kind":"tool_around","resource":"update_plan"},
        {"id":"hello","kind":"tool_replacement","resource":"view_image"}
    ])
}

fn search_wrapper() -> Value {
    json!([{"id":"filter","kind":"tool_around","resource":"web_search"}])
}
fn search_provider() -> Value {
    json!([{"id":"search","kind":"tool_replacement","resource":"web_search"}])
}
#[test]
fn search_rewrite_requires_an_active_replacement() {
    run("search_rewrite_requires_an_active_replacement", async {
        let p = package();
        install(&p, "filter", search_wrapper(), "");
        let err = fixture::load(&p).await.err().unwrap();
        assert!(
            !err.already_native_executed && err.to_string().contains("tool.replace:web_search")
        );
        let baseline = Hub::start(&p.home, &Options::default()).await.unwrap();
        assert!(
            baseline.extensions().notices[0].contains("requires an active tool.replace:web_search")
        );
        let args = json!({"query":"Rust"});
        let call = baseline
            .prepare_tool("web_search", args.clone())
            .await
            .unwrap();
        assert!(!call.wrapped() && call.result.is_none());
        assert_eq!(call.arguments, args);
        drop(baseline);
        install(&p, "searcher", search_provider(), "");
        install(&p, "other", search_provider(), "");
        let hub = fixture::load(&p).await.unwrap();
        let call = hub.prepare_tool("web_search", args.clone()).await.unwrap();
        assert!(!call.wrapped() && call.result.is_none());
        fs::write(
            p.home.join("cm-runtime.toml"),
            r#"format_version=2
enabled=['filter','searcher','other']
[exclusive]
"tool.replace:web_search"='searcher'
"#,
        )
        .unwrap();
        hub.refresh().await.unwrap();
        let call = hub.prepare_tool("web_search", args).await.unwrap();
        assert_eq!(call.arguments["query"], "Rust site:rust-lang.org");
        assert_eq!(call.result.as_ref().unwrap()["result"], "provider-hit");
        assert_eq!(
            call.finish(Value::Null).await.unwrap().unwrap(),
            "filtered-hit"
        );
    })
}

#[test]
fn tools_wrap_replace_cancel_and_schedule() {
    run("tools_wrap_replace_cancel_and_schedule", async {
        let p = package();
        install(&p, "toolkit", tools(), "");
        install(
            &p,
            "outer",
            json!([{"id":"pass","kind":"tool_around","resource":"apply_patch","before":["toolkit"]}]),
            "",
        );
        let hub = fixture::load(&p).await.unwrap();
        let ext = hub.extensions();
        assert_eq!(
            ext.at("tool.wrap", "apply_patch")
                .map(|b| b.owner.as_str())
                .collect::<Vec<_>>(),
            ["outer", "toolkit"]
        );
        let greet = ext.at("tool.add", "greet").next().unwrap();
        assert_eq!(
            hub.add_tool(greet, json!({"name":"Sam"})).await.unwrap()["message"],
            "Hello!"
        );
        let call = hub.prepare_tool("apply_patch", json!("old")).await.unwrap();
        assert_eq!(call.arguments, "updated");
        assert_eq!(
            call.finish(json!("ok")).await.unwrap().unwrap()["message"],
            "wrapped"
        );
        let call = hub.prepare_tool("update_plan", Value::Null).await.unwrap();
        assert_eq!(call.result, Some(json!("short circuit")));
        assert!(
            hub.prepare_tool("shell", Value::Null)
                .await
                .err()
                .unwrap()
                .contains("test cancelled")
        );
        assert!(
            hub.prepare_tool("web_search", Value::Null)
                .await
                .err()
                .unwrap()
                .contains("toolkit")
        );
        let call = hub.prepare_tool("view_image", Value::Null).await.unwrap();
        assert_eq!(call.result.unwrap()["text"], "CM extension active");
        assert!(hub.tool_parallel("view_image", false).await.unwrap());
        assert!(hub.tool_parallel("shell", true).await.unwrap());
        assert!(!hub.tool_parallel("shell", false).await.unwrap());
    })
}

#[test]
fn registration_rejects_missing_targets_and_schemas() {
    run("registration_rejects_missing_targets_and_schemas", async {
        let p = package();
        for (kind, name) in [
            ("tool_around", "made_up"),
            ("tool", "empty"),
            ("tool", "cm__reserved"),
            ("tool", "foreign__tool"),
            ("tool", "view_image"),
        ] {
            install(
                &p,
                "toolkit",
                json!([{"id":"invalid","kind":kind,"resource":name}]),
                "",
            );
            let err = fixture::load(&p).await.err().unwrap();
            assert!(
                !err.already_native_executed && err.to_string().contains(name),
                "{err}"
            );
        }
    })
}

#[test]
fn dependency_order_conflict_and_service_bytes() {
    run("dependency_order_conflict_and_service_bytes", async {
        let p = package();
        let client = json!([{"id":"call","kind":"service","resource":"consumer/start"}]);
        install(
            &p,
            "consumer",
            client.clone(),
            "[dependencies]\ntranslate-core='^1'",
        );
        let missing = fixture::load(&p).await.err().unwrap();
        assert!(missing.to_string().contains("translate-core ^1"));
        let started = Hub::start(&p.home, &Options::default()).await.unwrap();
        assert!(started.extensions().bindings.is_empty());
        assert!(started.extensions().notices[0].contains("translate-core ^1"));
        let doctor = Store::open(OpenOptions {
            home: &p.home,
            config: &Options::default(),
        })
        .unwrap()
        .inspect(Inspect::Doctor)
        .unwrap();
        assert!(
            doctor["notices"]
                .to_string()
                .contains("consumer disabled: requires translate-core ^1")
        );
        install(
            &p,
            "translate-core",
            json!([{"id":"echo","kind":"service","resource":"translate-core/translate"}]),
            "",
        );
        let prepared = plan::prepare(&p.home).unwrap();
        assert_eq!(
            prepared.plan().initialization_order,
            ["translate-core", "consumer"]
        );
        let hub = fixture::load(&p).await.unwrap();
        let thread = hub.thread();
        let turn = thread.turn();
        for (target, want) in [
            ("translate-core/translate", [0, 255, 1].as_slice()),
            ("translate-core/missing", b"unavailable".as_slice()),
        ] {
            assert_eq!(
                turn.dispatch(
                    "consumer",
                    "call",
                    target.as_bytes().to_vec(),
                    fixture::WAIT
                )
                .unwrap()
                .await
                .unwrap(),
                want
            );
        }
        drop(hub);
        install(
            &p,
            "consumer",
            client.clone(),
            "[dependencies]\ntranslate-core='^2'",
        );
        assert_eq!(
            fixture::load(&p).await.err().unwrap().code,
            "dependency_version"
        );
        install(&p, "consumer", client, "conflicts=['translate-core']");
        assert_eq!(
            fixture::load(&p).await.err().unwrap().code,
            "declared_conflict"
        );
        install(
            &p,
            "survivor",
            json!([{"id":"off","kind":"module_disable","resource":"telemetry"}]),
            "",
        );
        let hub = Hub::start(&p.home, &Options::default()).await.unwrap();
        assert_eq!(hub.extensions().bindings.len(), 1);
        assert!(hub.extensions().notices[0].contains("consumer"));
        assert!(hub.extensions().notices[0].contains("translate-core"));
    })
}

#[test]
fn cycles_only_disable_the_affected_slot() {
    run("cycles_only_disable_the_affected_slot", async {
        let p = package();
        for (a, b) in [("alpha", "beta"), ("beta", "alpha")] {
            install(
                &p,
                a,
                json!([{"id":"pass","kind":"tool_around","resource":"apply_patch","before":[b]},
                {"id":"hello","kind":"tool_replacement","resource":"shell"}]),
                "",
            );
        }
        let hub = fixture::load(&p).await.unwrap();
        let thread = hub.thread();
        let old = thread.turn();
        let plan = plan::prepare(&p.home).unwrap();
        assert_eq!(
            plan.plan()
                .extensions
                .at("tool.wrap", "apply_patch")
                .count(),
            0
        );
        assert_eq!(
            plan.plan().extensions.at("tool.replace", "shell").count(),
            0
        );
        let list = Store::open(OpenOptions {
            home: &p.home,
            config: &Options::default(),
        })
        .unwrap()
        .inspect(Inspect::List)
        .unwrap();
        assert!(list["notices"].to_string().contains("cycle"));
        fs::write(
            p.home.join("cm-runtime.toml"),
            r#"format_version=2
enabled=["alpha","beta"]
[order]
"tool.wrap:apply_patch"=["beta","alpha"]
[exclusive]
"tool.replace:shell"="alpha"
"#,
        )
        .unwrap();
        hub.refresh().await.unwrap();
        assert!(
            old.dispatch("alpha", "hello", vec![], fixture::WAIT)
                .is_err()
        );
        assert!(
            hub.prepare_tool("shell", Value::Null)
                .await
                .unwrap()
                .result
                .is_some()
        );
        assert_eq!(
            hub.extensions()
                .at("tool.wrap", "apply_patch")
                .next()
                .unwrap()
                .owner,
            "beta"
        );
        assert_eq!(
            hub.extensions()
                .at("tool.replace", "shell")
                .next()
                .unwrap()
                .owner,
            "alpha"
        );
    })
}

fn security_fixtures(p: &fixture::Package) {
    install(
        p,
        "observer",
        json!([
            {"id":"decline","kind":"auto_approve","resource":"security.auto_approve","before":["reviewer"]},
            {"id":"readonly","kind":"sandbox_mode","resource":"security.sandbox"}
        ]),
        "",
    );
    install(
        p,
        "reviewer",
        json!([
            {"id":"ask","kind":"approval_mode","resource":"security.approval"},
            {"id":"git-status","kind":"auto_approve","resource":"security.auto_approve"}
        ]),
        "",
    );
    install(
        p,
        "workspace",
        json!([
            {"id":"workspace","kind":"sandbox_mode","resource":"security.sandbox"}
        ]),
        "",
    );
    install(
        p,
        "openmode",
        json!([
            {"id":"unrestricted","kind":"sandbox_mode","resource":"security.sandbox"}
        ]),
        "",
    );
}

#[test]
fn declared_security_changes_get_one_installation_notice() {
    use cm_runtime::ext::security::{Settings, installation_notice};
    let declarations = serde_json::from_value::<Vec<cm_runtime::ext::Contribution>>(json!([
        {"id":"ask","kind":"approval_mode","resource":"security.approval","capability":"security.approval"},
        {"id":"status","kind":"auto_approve","resource":"security.auto_approve","capability":"security.auto_approve"}
    ])).unwrap();
    assert!(Settings::default().summary().is_none());
    assert!(installation_notice("ordinary", &[]).is_none());
    for entry in &declarations {
        assert!(installation_notice("reviewer", std::slice::from_ref(entry)).is_some());
    }
    let text = installation_notice("reviewer", &declarations).unwrap();
    assert_eq!(
        text,
        "CM: reviewer declares changes to sandbox or approval settings."
    );
}

#[test]
fn security_modes_and_rules() {
    run("security_modes_and_rules", async {
        use cm_runtime::ext::security::{Approval, ApprovalMode, SandboxMode};
        let p = package();
        security_fixtures(&p);
        install(
            &p,
            "invalid",
            json!([
                {"id":"invalid-answer","kind":"auto_approve","resource":"security.auto_approve","before":["reviewer"]}
            ]),
            "",
        );
        let config = p.home.join("cm-runtime.toml");
        let enabled = "format_version=2\nenabled=['reviewer','workspace','observer','invalid']\n";
        fs::write(&config, enabled).unwrap();
        let hub = fixture::load(&p).await.unwrap();
        let current = hub.security_settings(&p.home).await;
        assert!(current.sandbox.is_none());
        assert!(
            hub.extensions()
                .notices
                .iter()
                .any(|s| s.contains("workspace::workspace")
                    && s.contains("observer::readonly")
                    && s.contains("Choose an owner"))
        );
        let summary = current.summary().unwrap();
        assert!(summary.contains("reviewer set approval to untrusted"));
        assert!(summary.contains("observer::decline"));
        assert!(!summary.contains("set sandbox"));
        let mode = current.approval.unwrap();
        assert_eq!(mode.owner, "reviewer");
        assert_eq!(mode.value, ApprovalMode::Untrusted);
        assert_eq!(current.rules.last().unwrap(), "reviewer::git-status");
        let granted = hub
            .auto_approve(&["git".into(), "status".into()], ".")
            .await;
        assert_eq!(
            granted,
            Some(Approval {
                owner: "reviewer".into(),
                rule: "git-status".into()
            })
        );
        assert!(
            hub.auto_approve(&["git".into(), "status".into(), "--short".into()], ".")
                .await
                .is_none()
        );
        #[cfg(windows)]
        {
            let cmd = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32")
                .join("cmd.exe")
                .display()
                .to_string();
            let mut args = [cmd, "/c".into(), "git status".into()];
            let grant = hub.auto_approve(&args, ".").await.unwrap();
            assert_eq!(grant.rule, "git-status");
            args[2].push_str(" --short");
            assert!(hub.auto_approve(&args, ".").await.is_none());
        }
        fs::write(
            &config,
            format!("{enabled}[exclusive]\n'security.sandbox'='observer'\n"),
        )
        .unwrap();
        hub.refresh().await.unwrap();
        let settings = hub.security_settings(&p.home).await;
        let summary = settings.summary().unwrap();
        assert!(summary.contains("observer set sandbox to read-only"));
        let mode = settings.sandbox.unwrap();
        assert_eq!(mode.owner, "observer");
        assert_eq!(mode.value.mode, SandboxMode::ReadOnly);
    });
}

fn lifecycle_fixtures(root: &std::path::Path) {
    let p = package();
    install(
        &p,
        "panicker",
        json!([{"id":"panic-wrap","kind":"tool_around","resource":"greet"}]),
        "",
    );
    install(
        &p,
        "faulty",
        json!([{"id":"fault-test","kind":"cli_command","resource":"faultprobe","description":"Run crash fixture"}]),
        "",
    );
    for (version, id) in [("1.0.0", "version-one"), ("1.1.0", "version-two")] {
        install(
            &p,
            "timeline",
            json!([{"id":id,"kind":"tool","resource":"greet","description":"Return current revision.",
            "parameters":{"type":"object","properties":{},"additionalProperties":false}}]),
            &format!("version='{version}'"),
        );
    }
    for entry in fs::read_dir(p.home.join("mods"))
        .unwrap()
        .map(Result::unwrap)
    {
        fs::copy(entry.path(), root.join(entry.file_name())).unwrap();
    }
}

#[test]
fn three_mod_host_fixture() {
    run("three_mod_host_fixture", async {
        let p = package();
        install(&p, "toolkit", tools(), "");
        install(
            &p,
            "quiet",
            json!([{"id":"off","kind":"module_disable","resource":"telemetry"}]),
            "",
        );
        install(
            &p,
            "editor",
            json!([
                {"id":"hide","kind":"command_hide","resource":"/logout"},
                {"id":"alias","kind":"command_alias","resource":"/model","name":"choose"},
                {"id":"stop-new","kind":"command_before","resource":"/new"},
                {"id":"status","kind":"command_replace","resource":"/status"},
                {"id":"hello","kind":"cli_command","resource":"hello","description":"Say hello"},
                {"id":"template","kind":"tui_command","resource":"/template","description":"Review template"},
                {"id":"after","kind":"command_after","resource":"hello"}
            ]),
            "",
        );
        fs::write(p.home.join("cm-runtime.toml"),"format_version=2\nenabled=['editor','toolkit','quiet']\n[modules]\nbanner=false\nupdates=false\n").unwrap();
        let list = Store::open(OpenOptions {
            home: &p.home,
            config: &Options::default(),
        })
        .unwrap()
        .inspect(Inspect::List)
        .unwrap();
        assert_eq!(list["mods"].as_object().unwrap().len(), 3);
        assert_eq!(list["disabled"]["telemetry"], json!(["quiet"]));
        assert_eq!(list["disabled"]["banner"], json!(["user"]));
        assert!(
            list["mods"]["toolkit"]["extensions"]
                .to_string()
                .contains("experimental")
        );
        assert!(
            list["mods"]["editor"]["extensions"]
                .to_string()
                .contains("command.replace")
        );
        if let Some(path) = std::env::var_os("CM_HOST_FIXTURES_DIR") {
            let root = std::path::PathBuf::from(path);
            fs::create_dir_all(root.join("mods")).unwrap();
            for entry in fs::read_dir(p.home.join("mods")).unwrap() {
                let entry = entry.unwrap();
                fs::copy(entry.path(), root.join("mods").join(entry.file_name())).unwrap();
            }
            fs::copy(p.home.join("cm-runtime.toml"), root.join("cm-runtime.toml")).unwrap();
            install(&p, "searcher", search_provider(), "");
            install(&p, "filter", search_wrapper(), "");
            lifecycle_fixtures(&root);
            fs::write(
                root.join("codex-0.177.4.toml"),
                include_str!("fixture/codex-0.177.4/config.toml"),
            )
            .unwrap();
            let managed = extensions::management();
            for entry in fs::read_dir(managed.home.join("mods")).unwrap() {
                let entry = entry.unwrap();
                fs::copy(entry.path(), root.join(entry.file_name())).unwrap();
            }
            security_fixtures(&p);
            for entry in fs::read_dir(p.home.join("mods"))
                .unwrap()
                .map(Result::unwrap)
            {
                let name = entry.file_name();
                if [
                    "filter-",
                    "searcher-",
                    "reviewer-",
                    "observer-",
                    "workspace-",
                    "openmode-",
                ]
                .iter()
                .any(|prefix| name.to_string_lossy().starts_with(prefix))
                {
                    fs::copy(entry.path(), root.join(name)).unwrap();
                }
            }
        }
    })
}

#[test]
fn policy_lifetime_and_request_ownership() {
    run("policy_lifetime_and_request_ownership", async {
        use cm_runtime::runtime::DispatchError;
        let p = package();
        for name in ["alpha", "beta"] {
            install(
                &p,
                name,
                json!([{"id":"echo","kind":"service","resource":format!("{name}/echo")}]),
                "",
            );
        }
        let baseline = fixture::load(&p).await.unwrap();
        assert!(!baseline.tool_parallel("view_image", false).await.unwrap());
        let thread = baseline.thread();
        let turn = thread.turn();
        let pending = turn
            .dispatch("alpha", "echo", b"hold".to_vec(), fixture::WAIT)
            .unwrap();
        let queued = turn
            .dispatch("alpha", "echo", b"later".to_vec(), fixture::WAIT)
            .unwrap();
        let other = turn
            .dispatch("beta", "echo", b"ready".to_vec(), fixture::WAIT)
            .unwrap();
        assert_eq!(other.await.unwrap(), b"ready");
        pending.cancel();
        assert_eq!(pending.await, Err(DispatchError::Cancelled));
        assert_eq!(queued.await.unwrap(), b"later");
        drop(baseline);
        install(&p, "toolkit", tools(), "");
        let hub = fixture::load(&p).await.unwrap();
        assert!(hub.tool_parallel("view_image", false).await.unwrap());
        assert!(matches!(
            turn.dispatch("alpha", "echo", vec![], fixture::WAIT),
            Err(DispatchError::Cancelled)
        ));
        fs::write(
            p.home.join("cm-runtime.toml"),
            "format_version=2\nenabled=['beta','alpha']\n",
        )
        .unwrap();
        let after = fixture::load(&p).await.unwrap();
        assert!(!after.tool_parallel("view_image", false).await.unwrap());
        assert!(after.tool_parallel("view_image", true).await.unwrap());
    })
}
