// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 把用户选择先锁定成一份不可发布的请求，派发时不再解析分支或标签。
use std::env;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::plan::candidate::{
    self, BRANCH, Dispatch, Purpose, REPOSITORY, Request, Reuse, Source, is_sha,
};
use super::workers::{self, Kind};
use super::{Platform, Result, approval, capture, command};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    sha: String,
    platforms: Vec<String>,
    pipeline: Kind,
    bindings: Vec<Value>,
    candidate: Option<Value>,
    stages: Vec<String>,
    suites: Vec<String>,
    reuse: Reuse,
}

fn csv(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split(',').map(|v| v.trim().to_owned()).collect()
}

fn revision(root: &Path, spec: &str) -> Result<String> {
    let reference =
        if is_sha(spec) || spec.starts_with("refs/heads/") || spec.starts_with("refs/tags/") {
            spec.to_owned()
        } else if !spec.starts_with("refs/") {
            format!("refs/heads/{spec}")
        } else {
            return Err("只接受分支、标签或完整提交 SHA".into());
        };
    if !is_sha(&reference) {
        capture(command(root, "git").args(["check-ref-format", &reference]))?;
    }
    let url = format!("https://github.com/{REPOSITORY}.git");
    if env::var_os("GITHUB_ACTIONS").is_none() {
        if is_sha(&reference) {
            let kind = capture(command(root, "git").args(["cat-file", "-t", &reference]))?;
            if kind.stdout != b"commit\n" {
                return Err("指定对象不是提交".into());
            }
            return Ok(reference);
        }
        let refs = capture(command(root, "git").args([
            "ls-remote",
            "--exit-code",
            &url,
            &reference,
            &format!("{reference}^{{}}"),
        ]))?;
        let output = std::str::from_utf8(&refs.stdout)?;
        let sha = output
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter(|(sha, name)| {
                is_sha(sha) && (*name == reference || *name == format!("{reference}^{{}}"))
            })
            .max_by_key(|(_, name)| name.ends_with("^{}"));
        return sha
            .map(|(s, _)| s.to_owned())
            .ok_or("无法锁定远端引用".into());
    }
    capture(command(root, "git").args(["fetch", "--no-tags", "--depth=1", &url, &reference]))?;
    let rev = capture(command(root, "git").args(["rev-parse", "--verify", "FETCH_HEAD^{commit}"]))?;
    let sha = std::str::from_utf8(&rev.stdout)?.trim();
    if !is_sha(sha) || (is_sha(&reference) && sha != reference) {
        return Err("检出的源码与请求的 SHA 不符".into());
    }
    Ok(sha.to_owned())
}

impl Selection {
    fn parse(args: &[String], resolver: impl FnOnce(&str) -> Result<String>) -> Result<Self> {
        let mut flags = std::collections::BTreeMap::new();
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let value = match flag.as_str() {
                "--ref" | "--platforms" | "--pipeline" | "--stages" | "--suites" | "--reuse" => {
                    args.next().ok_or("手动测试选项缺少值")?.as_str()
                }
                "--rebuild" => "true",
                _ => return Err(format!("不支持的手动测试参数 {flag}").into()),
            };
            if flags.insert(flag.as_str(), value).is_some() {
                return Err(format!("重复的测试选项 {flag}").into());
            }
        }
        let get = |flag: &str| flags.get(flag).copied();
        let pipeline = get("--pipeline").unwrap_or("standard").parse()?;
        let reuse = match (get("--reuse"), get("--rebuild").is_some()) {
            (Some("rebuild") | None, true) | (Some("rebuild"), false) => Reuse::Rebuild,
            (Some("auto") | None, false) => Reuse::Auto,
            (Some("retest"), false) => Reuse::Retest,
            (Some("clean"), false) => Reuse::Clean,
            (Some("cold"), false) => Reuse::Cold,
            _ => return Err("复用模式无效或与 --rebuild 冲突".into()),
        };
        let stages = match get("--stages").unwrap_or("smoke") {
            "compile" => csv("setup,compile,report"),
            "test" => csv("setup,compile,test,report"),
            "smoke" => csv("setup,compile,test,smoke,report"),
            "package" => csv("setup,compile,test,smoke,package,report"),
            full => csv(full),
        };
        let suites = match get("--suites") {
            Some(s) if !s.is_empty() => csv(s),
            _ if stages.iter().any(|s| s == "smoke") => csv(&super::route::FULL.join(",")),
            _ => vec![],
        };
        let platforms = csv(get("--platforms").unwrap_or("linux-x64"));
        let selected = Self {
            sha: resolver(get("--ref").ok_or("必须指定 --ref")?)?,
            bindings: workers::mapping::manual(&platforms, pipeline)?,
            candidate: None,
            platforms,
            pipeline,
            stages,
            suites,
            reuse,
        };
        selected.validate()?;
        Ok(selected)
    }

    fn validate(&self) -> Result {
        if self.platforms.is_empty() {
            return Err("手动测试至少选择一个目标".into());
        }
        if self.bindings != workers::mapping::manual(&self.platforms, self.pipeline)? {
            return Err("构建库、工具摘要或测试执行范围已变更".into());
        }
        if let Some(pr) = &self.candidate
            && (pr["authorized"] != true
                || pr["head_repo"] != REPOSITORY
                || !pr["approval"].is_null()
                || pr["source"]["sha"] != self.sha
                || pr["source"]["pr"].as_u64().is_none_or(|n| n == 0)
                || self.pipeline != Kind::Mbx
                || !matches!(self.reuse, Reuse::Auto | Reuse::Retest)
                || self.stages != ["setup", "compile", "test", "smoke", "report"])
        {
            return Err("追加实验仅接受同仓维护者 PR 的 mbx auto 或 retest 冒烟".into());
        }
        for (index, name) in self.platforms.iter().enumerate() {
            Platform::find(name)?;
            if self.platforms[..index].contains(name) {
                return Err("平台重复".into());
            }
        }
        // 只有派发前才能取得入口提交。这里先核对全部可选字段。
        self.request(
            Dispatch {
                sha: self.sha.clone(),
                run_id: 1,
                attempt: 1,
            },
            self.sha.clone(),
        )
        .check(self.pipeline)
    }

    fn request(&self, dispatch: Dispatch, worker_sha: String) -> Request {
        Request {
            purpose: Purpose::Manual,
            source: Source {
                repository: REPOSITORY.into(),
                sha: self.sha.clone(),
                pr: None,
                base_ref: None,
                base_sha: None,
                head_sha: None,
            },
            dispatch,
            worker_sha,
            stages: self.stages.clone(),
            suites: self.suites.clone(),
            reuse: self.reuse,
        }
    }
}

pub(super) fn select(root: &Path, args: &[String]) -> Result {
    approval::trusted_checkout(root)?;
    let mut candidate = None;
    let mut selection = Selection::parse(args, |spec| {
        if let Some(pr) = spec.strip_prefix("refs/pull/") {
            let number = pr.strip_suffix("/merge").ok_or("需指定 PR 合并引用")?;
            let inspected = approval::inspect(root, number.parse()?)?;
            let sha = inspected.source.sha.clone();
            candidate = Some(serde_json::to_value(inspected)?);
            return Ok(sha);
        }
        revision(root, spec)
    })?;
    selection.candidate = candidate;
    selection.validate()?;
    println!("{}", serde_json::to_string(&selection)?);
    Ok(())
}

pub(super) fn queue(root: &Path) -> Result {
    approval::trusted_checkout(root)?;
    if env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_dispatch")
        || env::var("GITHUB_REF").as_deref() != Ok("refs/heads/main")
    {
        return Err("请从受信任的 main 手动工作流派发".into());
    }
    let selected: Selection = serde_json::from_str(&env::var("CM_TEST_SELECTION")?)?;
    selected.validate()?;
    if let Some(pr) = &selected.candidate {
        let number = pr["source"]["pr"].as_u64().ok_or("缺少 PR 编号")?;
        if serde_json::to_value(approval::inspect(root, number)?)? != *pr {
            return Err("实验 PR 的批准、候选或目标变更".into());
        }
    }
    revision(root, &selected.sha)?;
    let dispatch = Dispatch {
        sha: env::var("GITHUB_WORKFLOW_SHA")?,
        run_id: env::var("GITHUB_RUN_ID")?.parse()?,
        attempt: env::var("GITHUB_RUN_ATTEMPT")?.parse()?,
    };
    let heads = workers::manage::test_heads(root, selected.pipeline, &selected.platforms)?;
    let plans = selected
        .platforms
        .iter()
        .zip(heads)
        .map(|(name, head)| {
            let mut request = selected.request(dispatch.clone(), head);
            if let Some(pr) = &selected.candidate {
                request.purpose = Purpose::Pr;
                request.source = serde_json::from_value(pr["source"].clone())?;
            }
            candidate::make(root, Platform::find(name)?, selected.pipeline, request)
        })
        .collect::<Result<Vec<_>>>()?;
    if matches!(selected.reuse, Reuse::Auto | Reuse::Retest)
        && selected.stages.iter().any(|s| s == "test")
        && !selected.stages.iter().any(|s| s == "package")
        && (selected.sha == dispatch.sha || selected.candidate.is_some())
    {
        use std::process::Stdio;
        let candidate = selected.candidate.clone().unwrap_or_else(|| {
            json!({"authorized":true,"ref":"refs/heads/main",
                "source":plans[0]["source"],"head_repo":REPOSITORY,"approval":null})
        });
        let batch = json!({"candidate":candidate,
            "plans":plans,"dispatch":dispatch,"manifest": super::fingerprint::git::expected(root,&selected.sha)?});
        let mut child = command(root, "python3")
            .args(["-I", "-B", "xtask/src/ci/monitor.py"])
            .env("CM_COORDINATOR_XTASK", env::current_exe()?)
            .stdin(Stdio::piped())
            .spawn()?;
        serde_json::to_writer(
            child.stdin.take().ok_or("手动调度输入缺失")?,
            &json!({"actor":workers::DISPATCH_ACTOR,"manual":true,"batch":batch}),
        )?;
        if !child.wait()?.success() {
            return Err("手动验收失败，检查原始运行与调度报告".into());
        }
        return Ok(());
    }
    submit(root, &plans)
}

pub(super) fn submit(root: &Path, plans: &[Value]) -> Result {
    let mut runs = Vec::new();
    fs::create_dir_all(root.join("target"))?;
    for plan in plans {
        let repo = plan["worker"]["repository"]
            .as_str()
            .ok_or("缺少目标构建库")?;
        let id = workers::trigger(root, repo, BRANCH, plan)?;
        println!(
            "{} https://github.com/{repo}/actions/runs/{id}",
            plan["platform"]
        );
        runs.push(json!({"plan":plan,"run_id":id}));
        fs::write(
            root.join("target/ci-test-runs.json"),
            serde_json::to_vec_pretty(&runs)?,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(line: &str) -> Result<Selection> {
        let args: Vec<_> = line.split_whitespace().map(String::from).collect();
        Selection::parse(&args, |_| Ok("a".repeat(40)))
    }

    #[test]
    fn retest_cli_requires_new_execution_without_forcing_compilation() {
        let task=parse("--ref main --platforms windows-arm64 --pipeline standard --stages smoke --suites cli --reuse retest").unwrap();
        assert_eq!(task.reuse, Reuse::Retest);
        assert_eq!(task.suites, ["cli"]);
        assert_eq!(task.stages, ["setup", "compile", "test", "smoke", "report"]);
        let mbx = parse("--ref main --pipeline mbx --reuse retest").unwrap();
        assert_eq!(mbx.reuse, Reuse::Retest);
        assert_eq!(mbx.pipeline, Kind::Mbx);
    }

    #[test]
    fn locked_target_cannot_change_worker_architecture_tools_or_rights() {
        let original = parse("--ref main --platforms linux-x64,windows-x64").unwrap();
        let single = parse("--ref main --platforms linux-x64 --pipeline mbx").unwrap();
        assert_eq!(single.bindings.len(), 1);
        assert_eq!(single.bindings[0]["cache"], "mbx");
        assert_eq!(original.bindings[0]["cache"], "sccache");
        assert_eq!(original.bindings[1]["cache"], "sccache");
        for (key, value) in [
            ("project", json!("another")),
            ("task", json!("tag")),
            ("builder", json!("bazel")),
            ("repository_id", single.bindings[0]["repository_id"].clone()),
            ("tool_identity_sha256", json!("0".repeat(64))),
            ("environment", original.bindings[1]["environment"].clone()),
            ("roles", json!(["dispatch"])),
            ("cache_write", json!(true)),
        ] {
            let mut changed = original.clone();
            changed.bindings[0][key] = value;
            assert!(changed.validate().is_err(), "{key}");
        }
    }

    #[test]
    fn optional_pr_experiment_is_bound_to_the_maintainer_and_lane() {
        let mut job = parse("--ref main --pipeline mbx --platforms linux-x64").unwrap();
        let candidate = json!({"authorized":true, "approval":null, "head_repo":REPOSITORY,
            "source":{"sha":job.sha,"pr":42}});
        job.candidate = Some(candidate.clone());
        job.validate().unwrap();
        for (field, value) in [
            ("authorized", json!(false)),
            ("approval", json!({"review_id":1})),
            ("head_repo", json!("another/CM")),
            ("source", json!({"sha":"c".repeat(40),"pr":42})),
        ] {
            let mut changed = candidate.clone();
            changed[field] = value;
            job.candidate = Some(changed);
            assert!(job.validate().is_err());
        }
        let mut normal = parse("--ref main").unwrap();
        normal.candidate = Some(candidate);
        assert!(normal.validate().is_err());
    }

    #[test]
    fn manual_selection_freezes_revision_and_supports_five_modes() {
        let repo = crate::ci::plan_fixture();
        let dispatch = candidate::tests::example(repo.path(), Kind::Standard).dispatch;
        for mode in ["auto", "retest", "rebuild", "clean", "cold"] {
            let task = Selection::parse(
                &[
                    "--ref",
                    "demo",
                    "--platforms",
                    "linux-x64,windows-arm64",
                    "--suites",
                    "model-io",
                    "--reuse",
                    mode,
                ]
                .map(String::from),
                |_| Ok(dispatch.sha.clone()),
            )
            .unwrap();
            let mut saved = serde_json::to_value(&task).unwrap();
            assert_eq!(saved["reuse"], mode);
            assert_eq!(task.platforms.len(), 2);
            let next =
                Selection::parse(&["--ref".into(), "demo".into()], |_| Ok("b".repeat(40))).unwrap();
            let restored: Selection = serde_json::from_value(saved.clone()).unwrap();
            let req = restored.request(dispatch.clone(), "d".repeat(40));
            assert_ne!(next.sha, req.source.sha);
            assert_eq!(req.source.sha, dispatch.sha);
            assert_eq!(req.purpose, Purpose::Manual);
            for name in ["linux-x64", "windows-arm64"] {
                let plan = candidate::make(
                    repo.path(),
                    Platform::find(name).unwrap(),
                    Kind::Standard,
                    req.clone(),
                )
                .unwrap();
                assert_eq!(plan["reuse"], mode);
                assert_eq!(plan["suites"], json!(["model-io"]));
                assert_eq!(plan["cache"]["write"], false);
                assert!(plan["source"]["pr"].is_null());
            }
            saved["purpose"] = json!("tag");
            assert!(serde_json::from_value::<Selection>(saved).is_err());
        }
        let task = parse("--ref refs/tags/v1 --pipeline mbx --rebuild --stages package").unwrap();
        assert_eq!(task.stages, csv("setup,compile,test,smoke,package,report"));
        assert_eq!(task.pipeline, Kind::Mbx);
    }

    #[test]
    fn manual_subsets_cannot_become_pull_request_evidence() {
        let repo = crate::ci::plan_fixture();
        let dispatch = super::candidate::tests::example(repo.path(), Kind::Standard).dispatch;
        for (platform, suites) in [
            ("linux-x64", "model-io"),
            ("windows-arm64", "cli,extensions"),
        ] {
            let mut choice = parse(&format!(
                "--ref main --platforms {platform} --suites {suites}"
            ))
            .unwrap();
            choice.sha = dispatch.sha.clone();
            let mut request = choice.request(dispatch.clone(), "a".repeat(40));
            let plan = candidate::make(
                repo.path(),
                Platform::find(platform).unwrap(),
                Kind::Standard,
                request.clone(),
            )
            .unwrap();
            assert_eq!(plan["purpose"], "manual");
            assert_eq!(plan["platform"], platform);
            assert_eq!(plan["suites"], json!(csv(suites)));
            assert!(plan["source"]["pr"].is_null());
            request.purpose = Purpose::Pr;
            assert!(request.check(Kind::Standard).is_err());
        }
        assert!(parse("--ref main --pr 13 --suites cli").is_err());
        let route = crate::ci::route::classify(b"Cargo.lock\0");
        assert_eq!(
            route
                .targets
                .iter()
                .filter(|t| t.blocked_by.is_none())
                .count(),
            6
        );
        assert!(route.targets.iter().all(|t| t.suites.len() == 3));
    }

    #[test]
    fn invalid_or_publishing_selections_are_rejected() {
        for arg in [
            "--platforms other",
            "--platforms linux-x64,linux-x64",
            "--write",
            "--publish",
            "--reuse cold --rebuild",
            "--stages test --suites model-io",
            "--stages package,test",
            "--pipeline blaze --reuse auto",
            "--suites unknown",
            "--purpose push",
        ] {
            assert!(parse(&format!("--ref main {arg}")).is_err(), "{arg}");
        }
    }
}
