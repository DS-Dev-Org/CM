// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 普通推送的共享部分。调度计划和交付结果均绑定本次默认分支运行。
use super::{Dispatch, Kind, Platform, Result, command, manage, render_test};
use crate::ci::{
    fingerprint,
    plan::candidate::{self, Purpose, REPOSITORY, Request, Reuse, Source},
    route,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{env, fs, io::Write, path::Path, process::Stdio};

const INPUT: &str = "target/ci-main.json";
const OUTPUT: &str = "target/ci-main-results.json";

fn ordinary(s: &Dispatch, kind: Kind, whole: bool, event: &str, reference: &str) -> bool {
    whole
        && matches!(
            (kind, s.pipeline.as_str()),
            (Kind::Standard, "sccache") | (Kind::Mbx, "mbx")
        )
        && s.trigger == "push"
        && s.reference == "main"
        && event == "push"
        && reference == "refs/heads/main"
}

fn control(sha: &str) -> Result<candidate::Dispatch> {
    if env::var("GITHUB_REPOSITORY")? != REPOSITORY
        || env::var("GITHUB_EVENT_NAME")? != "push"
        || env::var("GITHUB_REF")? != "refs/heads/main"
        || env::var("GITHUB_SHA")? != sha
        || env::var("GITHUB_WORKFLOW_SHA")? != sha
    {
        return Err("推送任务的提交或入口不符".into());
    }
    Ok(candidate::Dispatch {
        sha: sha.to_owned(),
        run_id: env::var("GITHUB_RUN_ID")?.parse()?,
        attempt: env::var("GITHUB_RUN_ATTEMPT")?.parse()?,
    })
}

pub(super) fn prepare(
    root: &Path,
    s: &Dispatch,
    plans: &[(&Platform, Value)],
    kind: Kind,
    whole: bool,
) -> Result<Vec<String>> {
    if !ordinary(
        s,
        kind,
        whole,
        &env::var("GITHUB_EVENT_NAME").unwrap_or_default(),
        &env::var("GITHUB_REF").unwrap_or_default(),
    ) {
        return Ok(vec![]);
    }
    let dispatch = control(&s.sha)?;
    let source = Source {
        repository: REPOSITORY.into(),
        sha: s.sha.clone(),
        pr: None,
        base_ref: None,
        base_sha: None,
        head_sha: None,
    };
    let names = plans
        .iter()
        .map(|(p, _)| p.name.to_owned())
        .collect::<Vec<_>>();
    let heads = manage::production_heads(root, kind, &names)?;
    let mut tasks = vec![];
    let mut templates = json!({});
    for (name, worker_sha) in names.iter().zip(heads) {
        let platform = Platform::find(name)?;
        let template = render_test(REPOSITORY, platform, kind)?;
        templates[name] = json!(format!("{:x}", Sha256::digest(template)));
        tasks.push(candidate::make(
            root,
            platform,
            kind,
            Request {
                purpose: Purpose::Push,
                source: source.clone(),
                dispatch: dispatch.clone(),
                worker_sha,
                stages: ["setup", "compile", "test", "smoke", "report"]
                    .map(str::to_owned)
                    .to_vec(),
                suites: route::FULL.iter().map(|s| (*s).to_owned()).collect(),
                reuse: Reuse::Auto,
            },
        )?);
    }
    let batch = json!({"candidate":{"authorized":true,"ref":"refs/heads/main","source":source,
        "head_repo":REPOSITORY,"approval":null},"dispatch":dispatch,"plans":tasks,
        "manifest":fingerprint::git::expected(root,&s.sha)?,"test_templates":templates});
    fs::write(root.join(INPUT), serde_json::to_vec(&batch)?)?;
    Ok(names)
}

pub(super) fn resume(root: &Path, state: &mut Dispatch) -> Result<bool> {
    if !state
        .runs
        .iter()
        .any(|r| r.id.is_none() && r.conclusion.is_none())
    {
        return Ok(false);
    }
    let input = fs::read(root.join(INPUT))?;
    let batch: Value = serde_json::from_slice(&input)?;
    if batch["dispatch"] != serde_json::to_value(control(&state.sha)?)? {
        return Err("拒绝恢复不同的推送批次".into());
    }
    let mut child = command(root, "python3")
        .args(["-I", "-B", "xtask/src/ci/push.py"])
        .env("CM_COORDINATOR_XTASK", env::current_exe()?)
        .stdin(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("缺少派发输入")?
        .write_all(&input)?;
    if !child.wait()?.success() {
        return Err("正式验收协调失败".into());
    }
    let data: Value = serde_json::from_slice(&fs::read(root.join(OUTPUT))?)?;
    if data["dispatch"] != batch["dispatch"] {
        return Err("交付记录不属于当前推送".into());
    }
    if data["pending"] == true {
        return Ok(true);
    }
    for r in state
        .runs
        .iter_mut()
        .filter(|r| r.id.is_none() && r.conclusion.is_none())
    {
        let item = &data["deliveries"][&r.platform];
        if item["verified"] == true && item["repository"] == r.repo {
            r.id = Some(
                item["id"]
                    .as_u64()
                    .filter(|&n| n > 0)
                    .ok_or("缺少交付编号")?,
            );
        } else {
            r.conclusion = Some("共享验收或交付未通过".into());
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_main_only() {
        let mut s = Dispatch {
            sha: "1".repeat(40),
            trigger: "push".into(),
            pipeline: "sccache".into(),
            reference: "main".into(),
            version: None,
            runs: vec![],
        };
        let main = "refs/heads/main";
        assert!(ordinary(&s, Kind::Standard, true, "push", main));
        assert!(!ordinary(&s, Kind::Mbx, true, "push", main));
        s.pipeline = "mbx".into();
        assert!(ordinary(&s, Kind::Mbx, true, "push", main));
        assert!(!ordinary(&s, Kind::Standard, true, "push", main));
        s.pipeline = "sccache".into();
        assert!(!ordinary(&s, Kind::Standard, false, "push", main));
        for branch in ["refs/heads/release/v1", "refs/tags/v1.2.3"] {
            assert!(!ordinary(&s, Kind::Standard, true, "push", branch));
        }
        for trigger in ["backfill", "warmup", "tag", "manual", "mbx-upgrade"] {
            s.trigger = trigger.into();
            assert!(!ordinary(&s, Kind::Standard, true, "push", main));
        }
    }
}
