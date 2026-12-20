// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 调度只读取候选的 Git 对象，所有可执行代码都来自受信任的 checkout。
use std::env;
use std::path::Path;

use serde_json::{Value, json};

use super::plan::candidate::{self, Dispatch, Purpose, REPOSITORY, Request, Reuse};
use super::workers::{self, Kind};
use super::{Platform, Result, approval, capture, command, route};

fn verify_quick(pr: &Value, run: &Value, id: u64) -> Result {
    let source = &pr["source"];
    let linked = run["pull_requests"].as_array().is_some_and(|linked| {
        linked.iter().any(|link| {
            link["number"] == source["pr"]
                && link["head"]["sha"] == source["head_sha"]
                && link["base"]["ref"] == source["base_ref"]
                && link["base"]["sha"] == source["base_sha"]
        })
    });
    if !linked
        || run["id"] != id
        || run["event"] != "pull_request"
        || run["repository"]["full_name"] != REPOSITORY
        || run["head_repository"]["full_name"] != pr["head_repo"]
        || run["head_sha"] != source["head_sha"]
        || run["path"] != ".github/workflows/cm-pr.yml"
        || run["run_attempt"].as_u64().is_none_or(|n| n == 0)
    {
        return Err("快速检查不属于当前 PR 的来源和目标，不能沿用".into());
    }
    // pull_requests 反映当前关联，复用工作流的 SHA 才是当次快速检查的合并提交。
    let merge = source["sha"].as_str().ok_or("缺少模拟合并提交")?;
    let number = source["pr"].as_u64().ok_or("缺少 PR 编号")?;
    let path = format!("{REPOSITORY}/.github/workflows/cm-quick.yml@{merge}");
    let reference = format!("refs/pull/{number}/merge");
    let matches = run["referenced_workflows"].as_array().is_some_and(|flows| {
        flows
            .iter()
            .any(|flow| flow["path"] == path && flow["ref"] == reference && flow["sha"] == merge)
    });
    if !matches {
        return Err("快速检查实际使用的合并提交已过时或无法确认，请重新触发 PR 检查".into());
    }
    Ok(())
}

fn targets(route: &route::Route, authorized: bool) -> Vec<String> {
    route
        .targets
        .iter()
        .filter(|t| authorized && t.blocked_by.is_none())
        .map(|t| t.platform.to_owned())
        .collect()
}

// 不自动执行测试。即使是本地预览，也要先检查计划选中的测试入口。
// 只有默认分支实际调度时才绑定 workflow run 和 attempt。
pub(super) fn prepare(
    root: &Path,
    number: u64,
    quick: u64,
    dispatch: Option<Dispatch>,
) -> Result<Value> {
    let pr = approval::inspect(root, number)?;
    let identity = serde_json::to_value(&pr)?;
    let run = workers::api(root, &format!("repos/{REPOSITORY}/actions/runs/{quick}"))?;
    verify_quick(&identity, &run, quick)?;
    let source = &pr.source;
    let reference = format!("refs/pull/{number}/merge");
    if env::var_os("GITHUB_ACTIONS").is_some() {
        capture(command(root, "git").args([
            "fetch",
            "--no-tags",
            "--depth=2",
            &format!("https://github.com/{REPOSITORY}.git"),
            &reference,
        ]))?;
        let fetched = capture(command(root, "git").args(["rev-parse", "FETCH_HEAD"]))?;
        if std::str::from_utf8(&fetched.stdout)?.trim() != source.sha {
            return Err("预检时合并提交已经变化".into());
        }
    }
    let route = route::diff(
        root,
        source.base_sha.as_deref().ok_or("缺少 base")?,
        &source.sha,
    )?;
    let may_start =
        pr.authorized && (run["status"] != "completed" || run["conclusion"] == "success");
    let selected = targets(&route, may_start);
    let kind = Kind::Standard;
    let heads = if selected.is_empty() {
        vec![]
    } else {
        workers::manage::test_heads(root, kind, &selected)?
    };
    let mut plans = vec![];
    if let Some(control) = &dispatch {
        for (target, head) in route
            .targets
            .iter()
            .filter(|t| t.blocked_by.is_none())
            .zip(&heads)
        {
            let req = Request {
                purpose: Purpose::Pr,
                source: source.clone(),
                dispatch: control.clone(),
                worker_sha: head.clone(),
                stages: ["setup", "compile", "test", "smoke", "report"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
                suites: target.suites.iter().copied().map(String::from).collect(),
                reuse: Reuse::Auto,
            };
            plans.push(candidate::make(
                root,
                Platform::find(target.platform)?,
                kind,
                req,
            )?);
        }
    }
    let manifest = if plans.is_empty() {
        Value::Null
    } else {
        super::fingerprint::git::expected(root, &source.sha)?
    };
    Ok(
        json!({"manifest":manifest,"candidate":identity, "route":route, "quick":{"id":quick,"attempt":run["run_attempt"],
        "status":run["status"], "conclusion":run["conclusion"], "merge_sha":source.sha}, "targets":selected,
        "worker_heads":heads, "dispatch":dispatch, "plans":plans}),
    )
}

fn payload(root: &Path, cleanup: bool, event: &Value) -> Result<Value> {
    let parent = &event["workflow_run"];
    let number = parent["id"].as_u64().ok_or("触发运行编号缺失")?;
    if cleanup {
        if event["action"] != "completed"
            || parent["path"] != ".github/workflows/cm-acceptance.yml"
            || parent["head_branch"] != "main"
            || parent["repository"]["full_name"] != REPOSITORY
        {
            return Err("无法确认待清理的调度批次".into());
        }
        let attempt = parent["run_attempt"].as_u64().ok_or("调度尝试号缺失")?;
        let title = parent["display_title"].as_str().ok_or("调度批次标题缺失")?;
        let pr = title
            .strip_prefix("CM Acceptance PR")
            .ok_or("调度身份不符")?
            .parse::<u64>()?;
        return Ok(
            json!({"cancel":[pr,number,attempt],"interrupted":parent["conclusion"]!="success"}),
        );
    }
    if !matches!(event["action"].as_str(), Some("requested" | "in_progress"))
        || parent["path"] != ".github/workflows/cm-pr.yml"
        || parent["event"] != "pull_request"
    {
        return Err("只接受 PR 快速检查触发的派发".into());
    }
    let links = parent["pull_requests"]
        .as_array()
        .filter(|links| links.len() == 1)
        .ok_or("快速检查没有唯一关联的 PR")?;
    let pr = links[0]["number"].as_u64().ok_or("PR 编号缺失")?;
    let dispatch = Dispatch {
        sha: env::var("GITHUB_WORKFLOW_SHA")?,
        run_id: env::var("GITHUB_RUN_ID")?.parse()?,
        attempt: env::var("GITHUB_RUN_ATTEMPT")?.parse()?,
    };
    let batch = prepare(root, pr, number, Some(dispatch))?;
    Ok(json!({"batch":batch}))
}

pub(super) fn schedule(root: &Path, cleanup: bool) -> Result {
    use std::process::Stdio;
    approval::trusted_checkout(root)?;
    let entry = if cleanup {
        "cm-cleanup"
    } else {
        "cm-acceptance"
    };
    let workflow = format!("{REPOSITORY}/.github/workflows/{entry}.yml@refs/heads/main");
    if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_run")
        || env::var("GITHUB_WORKFLOW_REF").as_deref() != Ok(workflow.as_str())
    {
        return Err("调度或清理只允许由 CM 默认分支的指定工作流执行".into());
    }
    let event: Value = serde_json::from_slice(&std::fs::read(
        env::var_os("GITHUB_EVENT_PATH").ok_or("事件缺失")?,
    )?)?;
    let mut request = payload(root, cleanup, &event)?;
    request["xtask"] = json!(env::current_exe()?);
    request["actor"] = json!(workers::DISPATCH_ACTOR);
    let owner = workers::owner(REPOSITORY)?;
    request["repositories"] = json!(
        super::PLATFORMS
            .iter()
            .map(|p| Kind::Standard.worker(owner, p))
            .collect::<Vec<_>>()
    );
    let mut child = command(root, "python3")
        .args(["-I", "-B", "xtask/src/ci/monitor.py"])
        .env("CM_COORDINATOR_XTASK", env::current_exe()?)
        .stdin(Stdio::piped())
        .spawn()?;
    serde_json::to_writer(child.stdin.take().ok_or("调度输入流缺失")?, &request)?;
    if !child.wait()?.success() {
        return Err("CM Acceptance 未通过，请检查批次报告".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduler_events_and_evidence() {
        let package = std::env::current_dir().unwrap();
        let root = package.parent().unwrap();
        let python = if cfg!(windows) { "python" } else { "python3" };
        for script in [
            "test_monitor.py",
            "test_cost.py",
            "test_performance.py",
            "test_author_deps.py",
            "test_environment.py",
            "test_catalog.py",
            "test_coordination.py",
            "test_flow.py",
            "test_paired.py",
            "test_delivery.py",
            "test_execution.py",
            "test_storage.py",
        ] {
            capture(command(root, python).args(["-I", "-B", &format!("xtask/src/ci/{script}")]))
                .unwrap();
        }
        let event = json!({"action":"completed","workflow_run":{"id":19,"run_attempt":2,
            "path":".github/workflows/cm-acceptance.yml","head_branch":"main",
            "repository":{"full_name":REPOSITORY},"display_title":"CM Acceptance PR13"}});
        assert_eq!(
            payload(root, true, &event).unwrap()["cancel"],
            json!([13, 19, 2])
        );
        let mut foreign = event;
        foreign["workflow_run"]["path"] = json!(".github/workflows/cm-build.yml");
        assert!(payload(root, true, &foreign).is_err());
    }

    #[test]
    fn no_worker_for_docs_or_unapproved_changes_and_never_accept_stale_quick() {
        let docs = route::classify(b"docs/a.md");
        let host = route::classify(b"integration/codex/series");
        assert!(targets(&docs, true).is_empty());
        assert!(targets(&host, false).is_empty());
        assert_eq!(targets(&host, true), ["linux-x64"]);
        let pr = json!({"source":{"pr":13,"head_sha":"h","base_sha":"b","base_ref":"stacked",
            "sha":"c".repeat(40)},"head_repo":REPOSITORY});
        let quick = json!({"id":8,"event":"pull_request","run_attempt":1,
            "pull_requests":[{"number":13,"head":{"sha":"h"},"base":{"ref":"stacked","sha":"b"}}],
            "referenced_workflows":[{"ref":"refs/pull/13/merge","sha":"c".repeat(40),
                "path":format!("{REPOSITORY}/.github/workflows/cm-quick.yml@{}", "c".repeat(40))}],
            "repository":{"full_name":REPOSITORY},"head_repository":{"full_name":REPOSITORY},
            "head_sha":"h","path":".github/workflows/cm-pr.yml"});
        verify_quick(&pr, &quick, 8).unwrap();
        // 基线前移后，GitHub 会把旧运行的 pull_requests 也改成新基线。
        let mut previous = quick.clone();
        previous["referenced_workflows"][0]["sha"] = json!("a".repeat(40));
        assert!(verify_quick(&pr, &previous, 8).is_err());
        for pointer in [
            "/referenced_workflows",
            "/referenced_workflows/0/ref",
            "/referenced_workflows/0/path",
            "/pull_requests/0/base/sha",
            "/pull_requests/0/head/sha",
            "/pull_requests/0/number",
            "/head_repository/full_name",
            "/event",
            "/path",
            "/run_attempt",
        ] {
            let mut other = quick.clone();
            *other.pointer_mut(pointer).unwrap() = json!("stale");
            assert!(verify_quick(&pr, &other, 8).is_err(), "{pointer}");
        }
    }
}
