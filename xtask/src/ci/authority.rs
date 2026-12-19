// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 命令的额外保护。实际权限边界由独立作业及其最小权限令牌提供。
use super::Result;
use super::plan::candidate::REPOSITORY;
use std::env;

fn allowed(args: &[String], event: &str, repo: &str, branch: &str, test: bool) -> bool {
    let candidate = event == "pull_request" || branch == "refs/heads/ci-test" || test;
    match args.first().map(String::as_str) {
        Some("workers") if args.get(1).is_some_and(|s| s == "sync") => false,
        Some("storage") if args.iter().any(|s| s == "--yes") => {
            !candidate
                && event == "workflow_dispatch"
                && branch == "refs/heads/main"
                && repo == REPOSITORY
                && args.get(1).is_some_and(|s| s == "prune")
        }
        Some("cache") if args.get(1).is_some_and(|s| s == "prune") => {
            !candidate
                && event == "workflow_dispatch"
                && branch == "refs/heads/main"
                && repo.starts_with("DS-Dev-Org/CM-build-")
                && args[2..] == ["--this-run"]
        }
        Some("dispatch") => {
            !candidate
                && repo == REPOSITORY
                && args.len() == 2
                && match event {
                    "push" => {
                        branch == "refs/heads/main"
                            || branch.starts_with("refs/heads/release/")
                            || branch.starts_with("refs/tags/v")
                    }
                    "schedule" | "workflow_dispatch" => branch == "refs/heads/main",
                    _ => false,
                }
        }
        Some("wait" | "report") => !candidate && repo == REPOSITORY,
        Some("dispatch-plan") => !candidate || !args.iter().any(|arg| arg == "--write"),
        Some("preflight" | "pr-plan" | "schedule" | "cancel-tests") => {
            !candidate
                && repo == REPOSITORY
                && matches!(
                    event,
                    "workflow_run"
                        | "pull_request_target"
                        | "issue_comment"
                        | "push"
                        | "workflow_dispatch"
                )
        }
        _ => true,
    }
}

pub(super) fn check(args: &[String]) -> Result {
    let Ok(event) = env::var("GITHUB_EVENT_NAME") else {
        return Ok(());
    };
    let repo = env::var("GITHUB_REPOSITORY").unwrap_or_default();
    let branch = env::var("GITHUB_REF").unwrap_or_default();
    let test = env::var("CM_PLAN").is_ok_and(|raw| {
        !serde_json::from_str::<serde_json::Value>(&raw).is_ok_and(|v| v["schema"] == 1)
    });
    if !allowed(args, &event, &repo, &branch, test) {
        return Err("当前作业没有执行此维护或派发操作的权限".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci::{
        PLATFORMS,
        workers::{Kind, render_test},
    };

    fn words(command: &str) -> Vec<String> {
        command.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn ordinary_test_events_cannot_reach_writer_operations() {
        for (event, repo, branch, planned) in [
            ("pull_request", REPOSITORY, "refs/pull/13/merge", false),
            (
                "workflow_dispatch",
                "DS-Dev-Org/CM-build-linux-x64",
                "refs/heads/ci-test",
                true,
            ),
            ("workflow_dispatch", REPOSITORY, "refs/heads/main", true),
        ] {
            for cmd in [
                "workers sync --test",
                "workers sync --production",
                "cache prune --this-run",
                "cache prune --yes --platform linux-x64",
                "storage prune --platform linux-x64 --yes",
                "dispatch standard",
                "dispatch-plan linux-x64 standard --write",
                "schedule",
                "cancel-tests",
            ] {
                assert!(
                    !allowed(&words(cmd), event, repo, branch, planned),
                    "{event} {cmd}"
                );
            }
            assert!(allowed(
                &words("workers status"),
                event,
                repo,
                branch,
                planned
            ));
        }
        assert!(allowed(
            &words("dispatch standard"),
            "push",
            REPOSITORY,
            "refs/heads/main",
            false
        ));
        assert!(allowed(
            &words("cache prune --this-run"),
            "workflow_dispatch",
            "DS-Dev-Org/CM-build-linux-x64",
            "refs/heads/main",
            false
        ));
    }

    #[test]
    fn long_builds_resume_the_same_dispatch_with_scoped_tokens() {
        let dispatch = include_str!("../../../.github/workflows/cm-dispatch.yml");
        let wait = include_str!("../../../.github/actions/cm-wait/action.yml");
        assert_eq!(dispatch.matches("cargo xtask ci dispatch").count(), 1);
        assert_eq!(
            dispatch.matches("uses: ./.github/actions/cm-wait").count(),
            4
        );
        for previous in ["wait", "wait2", "wait3", "wait4", "wait5"] {
            assert!(dispatch.contains(&format!("if: steps.{previous}.outputs.pending == 'true'")));
        }
        assert!(wait.contains("cargo xtask ci wait"));
        assert!(wait.contains("steps.wait.outputs.pending"));
        assert!(wait.contains("inputs.shared == 'true' && 'write' || 'read'"));
        assert!(wait.contains("permission-contents: read"));
        assert!(!wait.contains("checkout@"));
        assert!(!wait.contains("ci dispatch"));
        let (_, report) = dispatch.split_once("id: report-token").unwrap();
        assert!(report.contains("permission-actions: read"));
        assert!(report.contains("steps.report-token.outputs.token"));
        assert!(!report.contains("permission-actions: write"));
    }

    #[test]
    fn quick_dependency_caches_have_distinct_keys_and_success_only_writers() {
        let quick = include_str!("../../../.github/workflows/cm-quick.yml");
        let (linux, windows) = quick.split_once("\n  abi-layout-windows:").unwrap();
        let gate = "save-if: ${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}";
        for (job, key) in [
            (linux, "cm-workspace"),
            (windows, "cm-windows-x64-workspace"),
        ] {
            let action = "uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0";
            assert_eq!(job.matches("uses: Swatinem/rust-cache@").count(), 1);
            assert_eq!(job.matches("shared-key:").count(), 1);
            let (before, after) = job.split_once(action).unwrap();
            let (cache, commands) = after.split_once("\n      - ").unwrap();
            assert!(before.contains("persist-credentials: false"));
            assert!(
                cache
                    .lines()
                    .any(|s| s.trim() == format!("shared-key: {key}"))
            );
            assert!(cache.contains("cache-on-failure: \"false\""));
            assert!(cache.lines().any(|s| s.trim() == gate));
            assert!(!cache.contains("cache-workspace-crates: true"));
            assert!(commands.contains("cargo xtask ci test-mods"));
            assert!(commands.contains("cargo xtask ci rust-tests"));
            assert!(commands.contains(
                "CARGO_ALIAS_XTASK=run --quiet --locked --package xtask --' >> \"$GITHUB_ENV\""
            ));
            assert!(!commands.contains("--target-dir target-xtask"));
        }
    }

    #[test]
    fn test_code_gets_no_app_maintenance_or_release_credentials() {
        let quick = include_str!("../../../.github/workflows/cm-quick.yml");
        let pr = include_str!("../../../.github/workflows/cm-pr.yml");
        let dispatch = include_str!("../../../.github/workflows/cm-dispatch.yml");
        assert!(dispatch.contains("permission-actions: write"));
        assert!(dispatch.contains("permission-contents: read"));
        assert!(!dispatch.contains("permission-contents: write"));
        for caller in [
            include_str!("../../../.github/workflows/cm-build.yml"),
            include_str!("../../../.github/workflows/cm-mbx-update.yml"),
        ] {
            assert!(!caller.contains("secrets: inherit"));
        }
        let forbidden = [
            "secrets.",
            "secrets:",
            "contents: write",
            "actions: write",
            "id-token: write",
            "packages: write",
            "create-github-app-token",
            "persist-credentials: true",
            "git push",
            "cache prune",
            "cache/save@",
        ];
        let inspect = |text: &str| {
            for key in forbidden {
                assert!(
                    !text.contains(key),
                    "unexpected permission or operation {key}"
                );
            }
            assert!(text.contains("contents: read"));
            assert_eq!(
                text.matches("uses: actions/checkout@").count(),
                text.matches("persist-credentials: false").count()
            );
        };
        let coordinator = include_str!("../../../.github/workflows/cm-coordinate.yml");
        inspect(coordinator);
        for text in [
            "queue: max",
            "github.actor_id == '367684286'",
            "github.ref == 'refs/heads/main'",
            "ref: ${{ github.workflow_sha }}",
            "python3 -I -B xtask/src/ci/reservation.py",
        ] {
            assert!(coordinator.contains(text));
        }
        assert!(!coordinator.contains("cancel-in-progress"));
        inspect(quick);
        inspect(pr);
        let sandbox = include_str!("../../../.github/workflows/cm-linux-sandbox.yml");
        inspect(sandbox);
        assert!(sandbox.contains("cache-mode: read"));
        assert!(!sandbox.contains("cargo xtask ci"));
        assert!(!pr.contains("cargo xtask ci"));
        assert!(!quick.contains("host-required"));
        let acceptance = include_str!("../../../.github/workflows/cm-acceptance.yml");
        let cleanup = include_str!("../../../.github/workflows/cm-cleanup.yml");
        let watch = include_str!("../../../.github/actions/cm-acceptance/action.yml");
        for controller in [acceptance, cleanup] {
            assert!(controller.contains("workflow_run:"));
            assert!(controller.contains("github.ref == 'refs/heads/main'"));
            assert!(controller.contains("ref: ${{ github.workflow_sha }}"));
            assert!(controller.contains("persist-credentials: false"));
            assert!(!controller.contains("workflow_run.head_sha"));
            assert!(!controller.contains("contents: write"));
        }
        assert!(acceptance.contains("types: [in_progress]"));
        assert!(cleanup.contains("types: [completed]"));
        assert!(cleanup.contains("cargo xtask ci cancel-tests"));
        assert!(watch.contains("cargo xtask ci schedule pr"));
        assert!(watch.contains("permission-contents: read"));
        assert!(!watch.contains("checkout@"));
        let manual = include_str!("../../../.github/workflows/cm-test.yml");
        assert!(manual.contains("github.ref == 'refs/heads/main'"));
        assert_eq!(manual.matches("ref: ${{ github.workflow_sha }}").count(), 2);
        assert_eq!(manual.matches("persist-credentials: false").count(), 2);
        for denied in [
            "id-token: write",
            "permission-contents: write",
            "secrets: inherit",
            "ref: ${{ inputs.source }}",
            "gh release",
            "git push",
        ] {
            assert!(!manual.contains(denied));
        }
        for platform in PLATFORMS {
            for kind in [Kind::Standard, Kind::Mbx] {
                let workflow = render_test(REPOSITORY, platform, kind).unwrap();
                inspect(&workflow);
                assert!(workflow.contains("cache-mode: read"));
                assert!(!workflow.contains("GH_TOKEN:"));
            }
        }
    }
}
