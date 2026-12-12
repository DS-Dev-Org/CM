// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[path = "fixture/extensions.rs"]
mod extensions;
mod fixture;
use cm_runtime::commands::Catalog;
use extensions::{install, package, run};
use serde_json::json;

#[test]
fn slash_and_cli_share_interception_and_ownership() {
    run("slash_and_cli_share_interception_and_ownership", async {
        let p = package();
        install(
            &p,
            "editor",
            json!([
                {"id":"hide","kind":"command_hide","resource":"/logout"},
                {"id":"alias","kind":"command_alias","resource":"/model","name":"choose"},
                {"id":"stop-new","kind":"command_before","resource":"/new"},
                {"id":"status","kind":"command_replace","resource":"/status"},
                {"id":"template","kind":"tui_command","resource":"/template","description":"Review template"},
                {"id":"hello","kind":"cli_command","resource":"hello","description":"Say hello"},
                {"id":"after","kind":"command_after","resource":"hello"},
                {"id":"rename","kind":"command_rename","resource":"exec","name":"execute"}
            ]),
            "",
        );
        let hub = fixture::load(&p).await.unwrap();
        let catalog = Catalog::build(
            &hub.extensions(),
            ["/logout", "/model", "/new", "/status", "exec"].map(str::to_owned),
        )
        .unwrap()
        .0;
        let command = |name: &str| hub.command(&catalog[name], "review", false);
        assert!(command("/logout").await.unwrap_err().contains("editor"));
        assert!(command("/choose").await.unwrap().builtin);
        assert_eq!(catalog["/choose"].target, "/model");
        assert!(command("exec").await.is_err());
        assert_eq!(catalog["execute"].target, "exec");
        assert!(command("execute").await.unwrap().builtin);
        let cancelled = command("/new").await.unwrap();
        assert!(!cancelled.builtin && cancelled.cancelled);
        assert!(
            cancelled.outputs[0]
                .1
                .notice
                .as_deref()
                .unwrap()
                .contains("editor: work in progress")
        );
        let status = command("/status").await.unwrap();
        assert!(!status.builtin);
        assert_eq!(
            catalog["/status"].attribution,
            ["command.replace by editor"]
        );
        assert_eq!(
            status.outputs[0].1.text.as_deref(),
            Some("CM extension active")
        );
        let template = &command("/template").await.unwrap().outputs[0].1;
        assert_eq!(
            template.input.as_deref(),
            Some("Review the following changes")
        );
        assert!(template.confirm.is_some() && template.notice.is_some());
        assert!(!command("hello").await.unwrap().builtin);
        assert_eq!(
            hub.command(&catalog["hello"], "", true)
                .await
                .unwrap()
                .outputs[0]
                .1
                .notice
                .as_deref(),
            Some("command finished")
        );
        assert!(
            Catalog::build(&hub.extensions(), ["/template".to_string()])
                .unwrap_err()
                .contains("command.replace")
        );
    })
}

#[test]
fn management_and_closed_subsystems_are_protected() {
    run("management_and_closed_subsystems_are_protected", async {
        let p = package();
        for (kind, resource) in [
            ("cli_command", "help"),
            ("command_hide", "mod"),
            ("command_replace", "self"),
            ("module_disable", "sessions"),
            ("module_disable", "commands.mod"),
        ] {
            install(
                &p,
                "editor",
                json!([{"id":"action","kind":kind,"resource":resource}]),
                "",
            );
            let err = fixture::load(&p).await.err().unwrap();
            assert!(!err.already_native_executed);
            assert!(err.to_string().contains(resource), "{err}");
        }
    })
}
