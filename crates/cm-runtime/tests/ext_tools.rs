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

#[test]
fn data_themes_and_keys_resolve_independently() {
    run("data_themes_and_keys_resolve_independently", async {
        use cm_runtime::ui::Style;
        use ratatui_core::style::{Color, Modifier};
        let tmp = cm_test_support::TempHome::new().unwrap();
        let home = tmp.path().join("cm");
        cm_runtime::runtime::create_home(&home).unwrap();
        cm_runtime::host::bind_launch("0.1.0", "0.175.0", &home).unwrap();
        let source = tmp.path().join("theme");
        fs::create_dir(&source).unwrap();
        for id in ["dawn", "dusk"] {
            let m = format!(
                r##"format_version=4
id="{id}"
kind="sdk"
version="1.0.0"
cm_api="^1.0"
[compat]
abi_major=1
abi_minor_min=0
abi_minor_max=0
host_api_min="0.0.0"
required_capabilities=["ui.theme","ui.key"]
[provenance]
repository="https://example.org/test"
revision="0000000000000000000000000000000000000000"
license="MIT"
release_notes="theme"
[[contributions]]
kind="theme"
id="colors"
capability="ui.theme"
resource="ui.theme"
[contributions.styles."diff.added"]
fg="#123456"
[[contributions]]
kind="key_binding"
id="switch"
capability="ui.key"
resource="ctrl+g"
name="{id}"
"##
            );
            for wrong in [
                m.replace("ctrl+g", "ctrl+]"),
                m.replace("#123456", "#12345z"),
            ] {
                assert!(cm_runtime::author::check_manifest(wrong.as_bytes(), false).is_err());
            }
            cm_runtime::author::check_manifest(m.as_bytes(), false).unwrap();
            fs::write(source.join("mod.toml"), m).unwrap();
            let (file, bytes) = cm_runtime::pack_cmod(&source).unwrap();
            assert!(file.ends_with("-any.cmod"));
            fs::write(home.join("mods").join(file), bytes).unwrap();
        }
        let cfg = home.join("cm-runtime.toml");
        let enabled = "format_version=2\nenabled=['dawn','dusk']\n";
        fs::write(&cfg, enabled).unwrap();
        let unselected = plan::prepare(&home).unwrap();
        let ext = &unselected.plan().extensions;
        assert!(ext.bindings.iter().all(|b| !b.active));
        assert_eq!(ext.notices.len(), 2);
        fs::write(
            &cfg,
            format!("{enabled}[exclusive]\n'ui.theme'='dawn'\n'ui.key:ctrl+g'='dusk'\n"),
        )
        .unwrap();
        let selected = plan::prepare(&home).unwrap();
        let ext = &selected.plan().extensions;
        assert_eq!(ext.at("ui.theme", "ui.theme").next().unwrap().owner, "dawn");
        let hub = Hub::load(&home, &Options::default()).await.unwrap();
        let ui = hub.ui();
        let base = Style::default()
            .fg(Color::Green)
            .bg(Color::Blue)
            .add_modifier(Modifier::ITALIC);
        assert_eq!(
            ui.style("diff.added", base),
            base.fg(Color::Rgb(0x12, 0x34, 0x56))
        );
        assert_eq!(ui.style("diff.removed", base), base);
        assert_eq!(ui.key_target("ctrl+g"), Some("dusk"));
        assert_eq!(ui.key_target("ctrl+]"), None);
    });
}

fn status_contributions() -> Value {
    json!([
        {"id":"meter","kind":"statusbar_right","resource":"ui.slot.statusbar.right"},
        {"id":"focus","kind":"key_binding","resource":"ctrl+g","name":"meter"}
    ])
}

#[test]
fn status_module_reports_slot_owners_and_disabled_hints() {
    run(
        "status_module_reports_slot_owners_and_disabled_hints",
        async {
            let p = package();
            for name in ["meter", "other"] {
                install(&p, name, status_contributions(), "");
            }
            install(
                &p,
                "quiet",
                json!([{"id":"hints","kind":"module_disable","resource":"footer.hints"}]),
                "",
            );
            install(
                &p,
                "custom",
                json!([{"id":"meter","kind":"statusbar_replace","resource":"ui.statusbar.replace"}]),
                "",
            );
            let config = p.home.join("cm-runtime.toml");
            let enabled = "format_version=2\nenabled=['meter','other','quiet','custom']\n";
            fs::write(&config, enabled).unwrap();
            let plan = plan::prepare(&p.home).unwrap();
            let slot = "ui.slot.statusbar.right";
            assert_eq!(plan.plan().extensions.at(slot, slot).count(), 0);
            assert!(
                plan.plan()
                    .extensions
                    .notices
                    .iter()
                    .any(|v| v.contains(slot))
            );
            fs::write(&config,format!("{enabled}[exclusive]\n'ui.slot.statusbar.right'='meter'\n'ui.key:ctrl+g'='meter'\n")).unwrap();
            let list = Store::open(OpenOptions {
                home: &p.home,
                config: &Options::default(),
            })
            .unwrap()
            .inspect(Inspect::List)
            .unwrap();
            assert_eq!(list["mods"]["quiet"]["disables"], json!(["footer.hints"]));
            assert_eq!(
                list["mods"]["custom"]["replaces"],
                json!(["ui.statusbar.replace"])
            );
            for (name, active) in [("meter", true), ("other", false)] {
                assert!(
                    list["mods"][name]["extensions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|e| e["point"] == slot && e["active"] == active && e["owner"] == name)
                );
            }
            let hub = fixture::load(&p).await.unwrap();
            let area = cm_runtime::ui::Rect::new(0, 0, 80, 1);
            let mut buf = cm_runtime::ui::Buffer::empty(area);
            assert!(hub.ui().footer(area, &mut buf, || |_| {}).is_empty());
            tokio::time::timeout(fixture::WAIT, async {
                loop {
                    hub.ui().footer(area, &mut buf, || |_| {});
                    if buf
                        .content
                        .iter()
                        .map(|c| c.symbol())
                        .collect::<String>()
                        .matches("Meter ready")
                        .count()
                        == 2
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            hub.finish().await;
        },
    );
}

#[test]
fn status_region_accepts_worker_frames_without_waiting_for_a_key() {
    use cm_runtime::ui::{Buffer, Rect};
    run(
        "status_region_accepts_worker_frames_without_waiting_for_a_key",
        async {
            let p = package();
            install(&p, "meter", status_contributions(), "");
            fs::write(
                p.home.join("cm-runtime.toml"),
                "format_version=2\nenabled=['meter']\n",
            )
            .unwrap();
            let entries = Store::open(OpenOptions {
                home: &p.home,
                config: &Options::default(),
            })
            .unwrap()
            .inspect(Inspect::List)
            .unwrap();
            assert!(
                entries["mods"]["meter"]["extensions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["module"] == "statusbar"
                        && e["active"] == true
                        && e["point"] == "ui.slot.statusbar.right")
            );
            let hub = fixture::load(&p).await.unwrap();
            let frame = || {
                let area = Rect::new(0, 0, 80, 1);
                let mut buf = Buffer::empty(area);
                let left = hub.ui().footer(area, &mut buf, || |_| {});
                assert_eq!(left.width, 48);
                buf.content
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
                    .trim()
                    .to_owned()
            };
            async fn wait_for(frame: &impl Fn() -> String, expected: &str) {
                tokio::time::timeout(fixture::WAIT, async {
                    while frame() != expected {
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap();
            }
            wait_for(&frame, "Meter ready").await;
            let ui = hub.ui();
            assert!(!ui.route("ctrl+g", false));
            assert!(!ui.route("ctrl+]", true));
            let start = std::time::Instant::now();
            assert!(ui.route("ctrl+g", true));
            assert!(!ui.route("ctrl+z", true));
            assert_eq!(frame(), "Meter ready");
            assert!(start.elapsed() < std::time::Duration::from_millis(500));
            drop(ui);
            wait_for(&frame, "Meter key received").await;
            hub.finish().await;
        },
    );
}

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
        let source = p.home.parent().unwrap().join("source");
        let original = || ["mod.toml", "mode.txt"].map(|file| fs::read(source.join(file)).unwrap());
        let initial = original();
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
        assert_eq!(original(), initial);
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
            install(&p, "meter", status_contributions(), "");
            for entry in fs::read_dir(p.home.join("mods"))
                .unwrap()
                .map(Result::unwrap)
            {
                let name = entry.file_name();
                if [
                    "filter-",
                    "meter-",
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
