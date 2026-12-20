// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 测试入口单独生成计划。来自候选的 Git 对象只以数据方式读取。
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;

use super::{Kind, Platform, Result, cache_inputs};
use crate::ci::SCCACHE_VERSION;

pub(in crate::ci) const REPOSITORY: &str = "DS-Dev-Org/CM";
pub(in crate::ci) const BRANCH: &str = "ci-test";
pub(in crate::ci) const WORKFLOW: &str = ".github/workflows/build.yml";
pub(in crate::ci) const PHASES: &[&str] = &["setup", "compile", "test", "smoke", "package"];

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(in crate::ci) enum Purpose {
    Push,
    Pr,
    Manual,
    Compare,
    MbxUpgrade,
    Protocol,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(in crate::ci) enum Reuse {
    Auto,
    Retest,
    Rebuild,
    Clean,
    Cold,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::ci) struct Source {
    pub repository: String,
    pub sha: String,
    pub pr: Option<u64>,
    pub base_ref: Option<String>,
    pub base_sha: Option<String>,
    pub head_sha: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::ci) struct Dispatch {
    pub sha: String,
    pub run_id: u64,
    pub attempt: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::ci) struct Request {
    pub purpose: Purpose,
    pub source: Source,
    pub dispatch: Dispatch,
    pub worker_sha: String,
    pub stages: Vec<String>,
    pub suites: Vec<String>,
    pub reuse: Reuse,
}

pub(in crate::ci) fn is_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn registered(name: &str) -> bool {
    include_str!("../suites.txt")
        .lines()
        .any(|s| s == name && !s.is_empty())
}

impl Request {
    pub(in crate::ci) fn check(&self, kind: Kind) -> Result {
        let source = &self.source;
        if source.repository != REPOSITORY {
            return Err("source.repository 必须是 CM 主仓库".into());
        }
        for (name, sha) in [
            ("source.sha", &source.sha),
            ("dispatch.sha", &self.dispatch.sha),
            ("worker_sha", &self.worker_sha),
        ] {
            if !is_sha(sha) {
                return Err(format!("{name} 必须是完整的小写 Git SHA").into());
            }
        }
        if self.dispatch.run_id == 0 || self.dispatch.attempt == 0 {
            return Err("dispatch.run_id 和 attempt 必须为正数".into());
        }
        let pr = source.pr.is_some_and(|n| n > 0)
            && source
                .base_ref
                .as_deref()
                .is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control))
            && source.head_sha.as_deref().is_some_and(is_sha)
            && source.base_sha.as_deref().is_some_and(is_sha);
        if self.purpose == Purpose::Pr {
            if !pr {
                return Err("PR 计划缺少有效的来源、目标或提交".into());
            }
        } else if source.pr.is_some()
            || source.base_ref.is_some()
            || source.head_sha.is_some()
            || source.base_sha.is_some()
        {
            return Err("非 PR 测试不得携带 PR 身份".into());
        }
        if self.purpose == Purpose::Push
            && (kind != Kind::Standard
                || self.reuse != Reuse::Auto
                || self.source.sha != self.dispatch.sha
                || self.stages != ["setup", "compile", "test", "smoke", "report"]
                || self.suites != super::super::route::FULL)
        {
            return Err("仅允许普通 main 推送在标准库核验完整必需范围".into());
        }
        if self.purpose == Purpose::Protocol {
            if self.stages != ["report"] || !self.suites.is_empty() || self.reuse != Reuse::Cold {
                return Err("协议检查只允许 report，不能选择套件或恢复缓存".into());
            }
            return Ok(());
        }
        if self.purpose == Purpose::MbxUpgrade && kind != Kind::Mbx {
            return Err("升级检查只能进入 mbx 库".into());
        }
        if matches!(self.purpose, Purpose::Compare | Purpose::MbxUpgrade)
            && (!matches!(self.reuse, Reuse::Rebuild | Reuse::Cold)
                || self.stages != ["setup", "compile", "test", "smoke", "report"]
                || self.suites != super::super::route::FULL)
        {
            return Err("升级和对照必须独立重编，实跑全部必需测试".into());
        }
        let Some((last, selected)) = self.stages.split_last() else {
            return Err("缺少 stages".into());
        };
        if last != "report"
            || selected.len() < 2
            || !PHASES.starts_with(&selected.iter().map(String::as_str).collect::<Vec<_>>())
        {
            return Err(
                "stages 必须按 setup,compile,test,smoke,package 的前缀选择并以 report 结尾".into(),
            );
        }
        if selected.len() >= 4 && self.suites.is_empty()
            || selected.len() < 4 && !self.suites.is_empty()
        {
            return Err("smoke 阶段必须且仅在执行时登记 suites".into());
        }
        if self.purpose == Purpose::Pr && selected.len() < 4 {
            return Err("PR 的 Host 计划必须含 smoke".into());
        }
        if self.suites.iter().any(|s| s == "artifact-probe")
            && (self.purpose != Purpose::Manual
                || self.suites.len() != 1
                || self.reuse != Reuse::Rebuild)
        {
            return Err("产物失败演练只允许手动重编并单独执行".into());
        }
        for (pos, suite) in self.suites.iter().enumerate() {
            if !registered(suite) || self.suites[..pos].contains(suite) {
                return Err(format!("未登记或重复的测试套件 {suite}").into());
            }
        }
        Ok(())
    }

    fn line(&self) -> &str {
        self.source
            .base_ref
            .as_deref()
            .filter(|line| {
                line.strip_prefix("release/").is_some_and(|v| {
                    !v.is_empty()
                        && v.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
                })
            })
            .unwrap_or("main")
    }
}

// 分支、用途和源码必须成组核验。测试来源不能借助主分支的恢复入口获得写权限。
pub(in crate::ci) fn read_only_entry(plan: &Value) -> bool {
    plan["cache"]["write"] == false
        && match plan["worker"]["branch"].as_str() {
            Some(BRANCH) => {
                matches!(plan["schema"].as_u64(), Some(2 | 3)) && plan["purpose"] != "push"
            }
            Some("main") => {
                plan["schema"] == 3
                    && plan["purpose"] == "push"
                    && plan["line"] == "main"
                    && plan["pipeline"] == "standard"
                    && plan["reuse"] == "auto"
                    && plan["source"]["pr"].is_null()
                    && plan["source"]["repository"] == REPOSITORY
                    && plan["source"]["sha"].as_str().is_some_and(is_sha)
                    && plan["source"]["sha"] == plan["dispatch"]["sha"]
            }
            _ => false,
        }
}

pub(in crate::ci) fn make(
    root: &Path,
    platform: &Platform,
    kind: Kind,
    request: Request,
) -> Result<Value> {
    request.check(kind)?;
    let line = request.line();
    let (toolchain, cache, mbx) = cache_inputs(root, &request.source.sha, platform, kind, line)?;
    if request.purpose != Purpose::MbxUpgrade
        && mbx
            .as_ref()
            .is_some_and(|tool| tool.version != crate::ci::MBX_VERSION.trim())
    {
        return Err("仅升级计划可以更换已锁定的 mbx 版本".into());
    }
    let work = kind.worker(REPOSITORY.split_once('/').unwrap().0, platform);
    let (branch, template) = if request.purpose == Purpose::Push {
        (
            "main",
            crate::ci::workers::render(REPOSITORY, platform, kind)?,
        )
    } else {
        (
            BRANCH,
            crate::ci::workers::render_test(REPOSITORY, platform, kind)?,
        )
    };
    let template_sha = format!("{:x}", sha2::Sha256::digest(template));
    Ok(json!({
        "schema": 2,
        "purpose": request.purpose,
        "source": request.source,
        "dispatch": request.dispatch,
        "worker": { "repository": work, "branch": branch, "path": WORKFLOW, "sha": request.worker_sha, "sha256": template_sha },
        "platform": platform.name,
        "pipeline": kind,
        "environment": platform.test_environment(),
        "toolchain": toolchain,
        "sccache_version": (kind == Kind::Standard).then_some(SCCACHE_VERSION),
        "stages": request.stages,
        "suites": request.suites,
        "reuse": request.reuse,
        "cache": cache,
        "mbx": mbx,
        "line": line,
    }))
}

#[cfg(test)]
pub(in crate::ci) mod tests {
    use super::*;
    use crate::ci::{PLATFORMS, capture, command};

    pub(in crate::ci) fn example(root: &Path, kind: Kind) -> Request {
        let head = capture(command(root, "git").args(["rev-parse", "HEAD"])).unwrap();
        let sha = String::from_utf8(head.stdout).unwrap().trim().to_owned();
        Request {
            purpose: Purpose::Pr,
            source: Source {
                repository: REPOSITORY.into(),
                sha: sha.clone(),
                pr: Some(12),
                base_ref: Some("refactor/m1-03-add-extension-points".into()),
                base_sha: Some("a".repeat(40)),
                head_sha: Some("b".repeat(40)),
            },
            dispatch: Dispatch {
                sha,
                run_id: 3456,
                attempt: 2,
            },
            worker_sha: "c".repeat(40),
            stages: "setup,compile,test,smoke,report"
                .split(',')
                .map(String::from)
                .collect(),
            suites: vec!["model-io".into()],
            reuse: if kind == Kind::Mbx {
                Reuse::Rebuild
            } else {
                Reuse::Auto
            },
        }
    }

    #[test]
    fn forced_runs_require_an_independent_build_and_every_required_suite() {
        use Reuse::*;
        let repo = crate::ci::plan_fixture();
        for kind in [Kind::Standard, Kind::Mbx] {
            let mut request = example(repo.path(), kind);
            request.source.pr = None;
            request.source.base_ref = None;
            request.source.head_sha = None;
            request.source.base_sha = None;
            for purpose in [Purpose::Compare, Purpose::MbxUpgrade] {
                request.purpose = purpose;
                for mode in [Auto, Retest, Rebuild, Clean, Cold] {
                    request.reuse = mode;
                    request.suites = ["cli", "extensions", "model-io"].map(String::from).to_vec();
                    let allowed = (purpose == Purpose::Compare || kind == Kind::Mbx)
                        && matches!(mode, Rebuild | Cold);
                    assert_eq!(request.check(kind).is_ok(), allowed);
                    request.suites.pop();
                    assert!(request.check(kind).is_err());
                }
            }
        }
    }

    #[test]
    fn test_plans_roundtrip_on_all_twelve_workers() {
        let repo = crate::ci::plan_fixture();
        let root = repo.path();
        let mut targets = std::collections::BTreeSet::new();
        for kind in [Kind::Standard, Kind::Mbx] {
            let request = example(root, kind);
            for platform in PLATFORMS {
                let plan = make(root, platform, kind, request.clone()).unwrap();
                let wire = serde_json::to_string(&plan).unwrap();
                let p: Value = serde_json::from_str(&wire).unwrap();
                let suffix = if kind == Kind::Mbx { "-mbx" } else { "" };
                let repo = format!("DS-Dev-Org/CM-build-{}{suffix}", platform.name);
                assert_eq!(p["schema"], 2);
                assert_eq!(p["purpose"], "pr");
                assert_eq!(
                    p["pipeline"],
                    if suffix.is_empty() { "standard" } else { "mbx" }
                );
                assert_eq!(p["worker"]["repository"], repo);
                assert!(targets.insert(repo));
                assert_eq!(p["worker"]["branch"], "ci-test");
                assert_eq!(p["worker"]["sha"], request.worker_sha);
                assert_eq!(p["worker"]["path"], ".github/workflows/build.yml");
                assert_eq!(p["source"]["sha"], request.source.sha);
                assert_eq!(p["source"]["base_sha"], "a".repeat(40));
                assert_eq!(p["dispatch"]["attempt"], 2);
                assert_eq!(p["platform"], platform.name);
                assert_eq!(p["environment"]["runner"], platform.runner);
                assert_eq!(
                    p["stages"],
                    json!(["setup", "compile", "test", "smoke", "report"])
                );
                assert_eq!(p["suites"], json!(["model-io"]));
                assert_eq!(p["line"], "main");
                assert_eq!(p["cache"]["write"], false);
                assert_eq!(p["cache"]["deps"]["paths"], platform.dependency_paths());
                assert_eq!(p["cache"]["sccache"].is_object(), kind == Kind::Standard);
                assert_eq!(p["mbx"].is_object(), kind == Kind::Mbx);
            }
        }
        assert_eq!(targets.len(), 12);
    }

    #[test]
    fn requests_cannot_lower_the_protocol_or_supply_a_cache() {
        let repo = crate::ci::plan_fixture();
        let root = repo.path();
        let request = example(root, Kind::Standard);
        let input = serde_json::to_value(&request).unwrap();
        for (key, value) in [
            ("cache", json!({"write":true})),
            ("schema", json!(1)),
            ("command", json!("extra")),
        ] {
            let mut data = input.clone();
            data[key] = value;
            assert!(serde_json::from_value::<Request>(data).is_err());
        }
        for (key, value) in [
            ("suites", json!(["unknown"])),
            ("worker_sha", json!("main")),
            ("stages", json!(["setup", "report"])),
            ("purpose", json!("manual")),
        ] {
            let mut data = input.clone();
            data[key] = value;
            let req = serde_json::from_value::<Request>(data).unwrap();
            assert!(req.check(Kind::Standard).is_err());
        }
    }
}
