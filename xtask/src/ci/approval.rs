// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 从主仓库 API 解析候选。受信任入口只读取 GitHub 元数据，不运行 PR 中的脚本。
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

use super::plan::candidate::{REPOSITORY, Source, is_sha};
use super::{Result, capture, command, workers::api};

#[derive(Debug, Serialize)]
pub(super) struct Candidate {
    pub source: Source,
    head_repo: String,
    author: String,
    pub authorized: bool,
    approval: Option<Approval>,
}

#[derive(Debug, Serialize)]
struct Approval {
    review_id: u64,
    reviewer: String,
    head_sha: String,
    base_ref: String,
}

impl Candidate {
    fn apply_reviews(
        &mut self,
        reviews: &[Value],
        can_write: impl Fn(&str) -> Result<bool>,
    ) -> Result {
        let head = self.source.head_sha.as_deref().ok_or("PR 缺少来源提交")?;
        let base = self.source.base_ref.as_deref().ok_or("PR 缺少目标分支")?;
        let expected = format!("/cm approve {base} {head}");
        let mut seen = std::collections::BTreeSet::new();
        // API 按提交时间升序返回。撤销和要求修改都使同一审阅者的旧批准失效。
        for review in reviews.iter().rev() {
            let Some(reviewer) = review["user"]["login"].as_str() else {
                continue;
            };
            if !matches!(
                review["state"].as_str(),
                Some("APPROVED" | "DISMISSED" | "CHANGES_REQUESTED")
            ) || !seen.insert(reviewer.to_ascii_lowercase())
            {
                continue;
            }
            if review["state"] == "APPROVED"
                && review["commit_id"] == head
                && review["body"]
                    .as_str()
                    .is_some_and(|body| body.trim() == expected)
                && !reviewer.eq_ignore_ascii_case(&self.author)
                && can_write(reviewer)?
            {
                self.approval = Some(Approval {
                    review_id: review["id"]
                        .as_u64()
                        .filter(|id| *id != 0)
                        .ok_or("审阅记录缺少 ID")?,
                    reviewer: reviewer.into(),
                    head_sha: head.into(),
                    base_ref: base.into(),
                });
                self.authorized = true;
                break;
            }
        }
        Ok(())
    }
}

fn reviews(root: &Path, path: &str) -> Result<Vec<Value>> {
    let mut all = Vec::new();
    for page in 1.. {
        let response = api(root, &format!("{path}/reviews?per_page=100&page={page}"))?;
        let Value::Array(rows) = response else {
            return Err("无法取得 PR 审阅列表".into());
        };
        let last = rows.len() < 100;
        all.extend(rows);
        if last {
            break;
        }
    }
    Ok(all)
}

fn field<'a>(record: &'a Value, path: &str) -> Result<&'a str> {
    record
        .pointer(path)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or_else(|| format!("PR 元数据缺少 {path}").into())
}

fn commit<'a>(record: &'a Value, path: &str) -> Result<&'a str> {
    let value = field(record, path)?;
    if !is_sha(value) {
        return Err(format!("PR {path} 提交无效").into());
    }
    Ok(value)
}

fn writer(root: &Path, login: &str) -> Result<bool> {
    if !login
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_[]".contains(&b))
    {
        return Err("无效的贡献者账号".into());
    }
    let response = api(
        root,
        &format!("repos/{REPOSITORY}/collaborators/{login}/permission"),
    )?;
    Ok(matches!(
        response["permission"].as_str(),
        Some("admin" | "maintain" | "write")
    ))
}

fn open_merge(pull: &Value, number: u64) -> Result<&str> {
    if number == 0
        || pull["number"] != number
        || pull["state"] != "open"
        || pull["merged"] != false
        || field(pull, "/base/repo/full_name")? != REPOSITORY
    {
        return Err("PR 仓库、编号或状态不符".into());
    }
    match pull["mergeable"].as_bool() {
        Some(true) => commit(pull, "/merge_commit_sha"),
        Some(false) => Err("PR 合并冲突，不能派发 Host".into()),
        None => Err("GitHub 尚未生成模拟合并提交".into()),
    }
}

fn resolve(
    number: u64,
    pull: &Value,
    merge: &Value,
    can_write: impl FnOnce(&str) -> Result<bool>,
) -> Result<Candidate> {
    let sha = open_merge(pull, number)?;
    let base = commit(pull, "/base/sha")?;
    let head = commit(pull, "/head/sha")?;
    let branch = field(pull, "/base/ref")?;
    let repo = field(pull, "/head/repo/full_name")?;
    let author = field(pull, "/user/login")?;
    if merge["sha"] != sha
        || merge["parents"].as_array().map(Vec::len) != Some(2)
        || merge["parents"][0]["sha"] != base
        || merge["parents"][1]["sha"] != head
    {
        return Err("模拟合并提交与当前目标、来源不一致，重新预检".into());
    }
    let authorized = repo == REPOSITORY && can_write(author)?;
    Ok(Candidate {
        source: Source {
            repository: REPOSITORY.into(),
            sha: sha.into(),
            pr: Some(number),
            base_ref: Some(branch.into()),
            base_sha: Some(base.into()),
            head_sha: Some(head.into()),
        },
        head_repo: repo.into(),
        author: author.into(),
        authorized,
        approval: None,
    })
}

pub(super) fn trusted_checkout(root: &Path) -> Result {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        return Ok(());
    }
    let revision = capture(command(root, "git").args(["rev-parse", "HEAD"]))?;
    let current = api(root, &format!("repos/{REPOSITORY}/git/ref/heads/main"))?;
    let sha = commit(&current, "/object/sha")?;
    if std::env::var("GITHUB_REPOSITORY").as_deref() != Ok(REPOSITORY)
        || std::env::var("GITHUB_WORKFLOW_REF")
            .ok()
            .is_none_or(|s| !s.ends_with("@refs/heads/main"))
        || std::env::var("GITHUB_WORKFLOW_SHA").as_deref() != Ok(sha)
        || std::str::from_utf8(&revision.stdout)?.trim() != sha
    {
        return Err("调度必须使用 CM 默认分支的工作流和受信任 checkout".into());
    }
    Ok(())
}

fn verify_base(pull: &Value, tip: &Value) -> Result {
    let name = field(pull, "/base/ref")?;
    if tip["ref"] != format!("refs/heads/{name}")
        || commit(tip, "/object/sha")? != commit(pull, "/base/sha")?
    {
        return Err("目标分支已变化，等待 GitHub 更新 PR 的模拟合并提交后重试".into());
    }
    Ok(())
}

pub(super) fn inspect(root: &Path, number: u64) -> Result<Candidate> {
    trusted_checkout(root)?;
    let path = format!("repos/{REPOSITORY}/pulls/{number}");
    let mut pull = api(root, &path)?;
    for _ in 0..4 {
        if !pull["mergeable"].is_null() || pull["state"] != "open" {
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
        pull = api(root, &path)?;
    }
    let sha = open_merge(&pull, number)?;
    // PR 基线和模拟合并可能一起滞后，即使两者彼此匹配也须核对实际分支头。
    let branch = field(&pull, "/base/ref")?
        .replace('%', "%25")
        .replace('#', "%23")
        .replace('{', "%7B")
        .replace('}', "%7D");
    let tip = api(root, &format!("repos/{REPOSITORY}/git/ref/heads/{branch}"))?;
    verify_base(&pull, &tip)?;
    let merge = api(root, &format!("repos/{REPOSITORY}/git/commits/{sha}"))?;
    let mut candidate = resolve(number, &pull, &merge, |author| writer(root, author))?;
    if !candidate.authorized {
        candidate.apply_reviews(&reviews(root, &path)?, |author| writer(root, author))?;
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn example() -> (Value, Value) {
        (
            json!({
                "number":13,"state":"open","merged":false,"mergeable":true,"merge_commit_sha":"c".repeat(40),
                "user":{"login":"author"},
                "base":{"ref":"refactor/m1-04","sha":"a".repeat(40),"repo":{"full_name":REPOSITORY}},
                "head":{"sha":"b".repeat(40),"repo":{"full_name":REPOSITORY}}
            }),
            json!({"sha":"c".repeat(40),"parents":[{"sha":"a".repeat(40)},{"sha":"b".repeat(40)}]}),
        )
    }

    #[test]
    fn fork_review_is_scoped_to_a_specific_head_and_base_branch() {
        let (mut pr, mut merge) = example();
        pr["head"]["repo"]["full_name"] = json!("viewer/CM");
        let approval = json!({"id":42,"state":"APPROVED","user":{"login":"maintainer"},
            "body":format!("/cm approve refactor/m1-04 {}","b".repeat(40)),"commit_id":"b".repeat(40)});
        let check = |pr: &Value, merge: &Value, reviews: &[Value], writer: bool| {
            let mut result = resolve(13, pr, merge, |_| Ok(true)).unwrap();
            result.apply_reviews(reviews, |_| Ok(writer)).unwrap();
            result
        };
        let valid = std::slice::from_ref(&approval);
        assert!(!check(&pr, &merge, &[], true).authorized);
        let result = check(&pr, &merge, valid, true);
        assert!(result.authorized);
        assert_eq!(result.approval.unwrap().review_id, 42);
        assert!(!check(&pr, &merge, valid, false).authorized);
        pr["labels"] = json!([{"name":"ci-approved"}]);
        assert!(!check(&pr, &merge, &[], true).authorized);
        let revoke = json!({"user":{"login":"maintainer"},"state":"CHANGES_REQUESTED"});
        assert!(!check(&pr, &merge, &[approval.clone(), revoke], true).authorized);
        pr["base"]["sha"] = json!("d".repeat(40));
        merge["parents"][0]["sha"] = pr["base"]["sha"].clone();
        pr["merge_commit_sha"] = json!("e".repeat(40));
        merge["sha"] = pr["merge_commit_sha"].clone();
        assert!(check(&pr, &merge, valid, true).authorized);
        pr["base"]["ref"] = json!("main");
        assert!(!check(&pr, &merge, valid, true).authorized);
        pr["base"]["ref"] = json!("refactor/m1-04");
        pr["head"]["sha"] = json!("f".repeat(40));
        merge["parents"][1]["sha"] = pr["head"]["sha"].clone();
        assert!(!check(&pr, &merge, valid, true).authorized);
    }

    #[test]
    fn coherent_but_obsolete_merge_cannot_hide_a_moved_base() {
        let (pull, _) = example();
        let mut tip = json!({"ref":"refs/heads/refactor/m1-04","object":{"sha":"a".repeat(40)}});
        verify_base(&pull, &tip).unwrap();
        tip["ref"] = json!("refs/heads/main");
        assert!(verify_base(&pull, &tip).is_err());
        tip["ref"] = json!("refs/heads/refactor/m1-04");
        tip["object"]["sha"] = json!("d".repeat(40));
        assert!(verify_base(&pull, &tip).is_err());
    }

    #[test]
    fn nested_pr_uses_merge_and_its_actual_parents() {
        let (mut pr, mut merge) = example();
        let first = resolve(13, &pr, &merge, |_| Ok(true)).unwrap();
        assert!(first.authorized);
        assert_eq!(first.source.base_ref.as_deref(), Some("refactor/m1-04"));
        assert_eq!(first.source.sha, "c".repeat(40));
        assert!(!resolve(13, &pr, &merge, |_| Ok(false)).unwrap().authorized);
        pr["base"]["sha"] = json!("d".repeat(40));
        assert!(resolve(13, &pr, &merge, |_| Ok(true)).is_err());
        pr["merge_commit_sha"] = json!("e".repeat(40));
        merge["sha"] = pr["merge_commit_sha"].clone();
        merge["parents"][0]["sha"] = pr["base"]["sha"].clone();
        let next = resolve(13, &pr, &merge, |_| Ok(true)).unwrap();
        assert_ne!(next.source.sha, first.source.sha);
        assert_eq!(next.source.head_sha, first.source.head_sha);
        assert_eq!(next.source.base_ref, first.source.base_ref);
        pr["head"]["repo"]["full_name"] = json!("fork/CM");
        assert!(!resolve(13, &pr, &merge, |_| Ok(true)).unwrap().authorized);
    }

    #[test]
    fn no_approval_can_fix_a_conflict_or_a_stale_merge() {
        let (pr, merge) = example();
        for (path, v) in [
            ("/mergeable", Value::Null),
            ("/mergeable", json!(false)),
            ("/merged", json!(true)),
            ("/state", json!("closed")),
            ("/head/sha", json!("d".repeat(40))),
            ("/base/repo/full_name", json!("example/other")),
            ("/merge_commit_sha", json!("head")),
        ] {
            let mut changed = pr.clone();
            *changed.pointer_mut(path).unwrap() = v;
            assert!(
                resolve(13, &changed, &merge, |_| Ok(true)).is_err(),
                "{path}"
            );
        }
    }
}
