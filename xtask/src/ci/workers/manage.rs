// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 读取同一批分支快照。只有显式 sync 才能进入写入路径。
use std::env;
use std::fs;
use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Kind, PLATFORMS, Platform, Result, capture, command, owner, render, render_test};
use crate::ci::plan::candidate::{BRANCH, REPOSITORY, WORKFLOW, is_sha};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Branch {
    Production,
    Test,
}

impl Branch {
    fn name(self) -> &'static str {
        match self {
            Self::Production => "main",
            Self::Test => BRANCH,
        }
    }

    fn version(self) -> u8 {
        match self {
            Self::Production => 1,
            Self::Test => 3,
        }
    }

    fn render(self, platform: &Platform, kind: Kind) -> Result<String> {
        match self {
            Self::Production => render(REPOSITORY, platform, kind),
            Self::Test => render_test(REPOSITORY, platform, kind),
        }
    }
}

struct Entry {
    repo: String,
    branch: Branch,
    expected: String,
    sha: Option<String>,
    actual: Option<String>,
    extra: bool,
}

impl Entry {
    fn current(&self) -> bool {
        !self.extra && self.actual.as_ref() == Some(&self.expected)
    }

    fn summary(&self) -> String {
        let status = if self.current() {
            "ok"
        } else if self.sha.is_none() {
            "missing-branch"
        } else if self.extra {
            "unexpected-workflows"
        } else if self.actual.is_none() {
            "missing-file"
        } else {
            "drift"
        };
        let version = match &self.actual {
            Some(content) if content.contains("CM_DELIVERY") => "1+3",
            Some(content) if content.contains("fromJSON(inputs.plan).schema == 1") => "1",
            Some(content)
                if content.contains("def contract(p):") && content.contains("CM_VERIFY") =>
            {
                "3"
            }
            Some(content) if content.contains("CM_VERIFY") => "2",
            _ => "-",
        };
        format!(
            "{} {} {} {WORKFLOW} protocol={version} expected={} sha256={:x} {status}",
            self.repo,
            self.branch.name(),
            self.sha.as_deref().unwrap_or("-"),
            if self.expected.contains("CM_DELIVERY") {
                "1+3".to_owned()
            } else {
                self.branch.version().to_string()
            },
            Sha256::digest(&self.expected)
        )
    }

    fn diff(&self) -> Result {
        if self.current() {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("actual.yml"),
            self.actual.as_deref().unwrap_or(""),
        )?;
        fs::write(dir.path().join("expected.yml"), &self.expected)?;
        let output = command(dir.path(), "git")
            .args([
                "diff",
                "--no-index",
                "--no-ext-diff",
                "--",
                "actual.yml",
                "expected.yml",
            ])
            .output()?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }
        // 来自远端的差异只是文本，不能成为工作流命令。
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            println!(
                "| {}",
                line.chars().filter(|c| !c.is_control()).collect::<String>()
            );
        }
        Ok(())
    }
}

fn snapshot(root: &Path, only: Option<Kind>) -> Result<Vec<Entry>> {
    let mut query = String::from("query {");
    let mut targets = Vec::new();
    for kind in [Kind::Standard, Kind::Mbx] {
        if only.is_some_and(|selected| selected != kind) {
            continue;
        }
        for platform in PLATFORMS {
            let org = owner(REPOSITORY)?;
            let repo = kind.worker(org, platform);
            let name = repo.split_once('/').unwrap().1;
            let id = format!("r{}", targets.len());
            query.push_str(&format!(
                r#" {id}:repository(owner:"{org}",name:"{name}"){{ nameWithOwner databaseId "#
            ));
            for branch in [Branch::Production, Branch::Test] {
                let name = branch.name();
                query.push_str(&format!(r#" v{}:ref(qualifiedName:"refs/heads/{name}"){{target{{oid ... on Commit {{
                    yaml:file(path:"{WORKFLOW}"){{object{{... on Blob{{text isTruncated}}}}}}
                    workflows:file(path:".github/workflows"){{object{{... on Tree{{entries{{name type}}}}}}}}
                }} }} }}"#, branch.version()));
            }
            query.push('}');
            targets.push((id, repo, platform, kind));
        }
    }
    query.push('}');
    let mut child = command(root, "gh")
        .args(["api", "graphql", "--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    serde_json::to_writer(
        child.stdin.take().ok_or("未打开 gh 输入")?,
        &json!({"query":query}),
    )?;
    let result = child.wait_with_output()?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).into_owned().into());
    }
    let answer: Value = serde_json::from_slice(&result.stdout)?;
    if !answer["errors"].is_null() {
        return Err(format!("构建库查询失败 {}", answer["errors"]).into());
    }
    let mut rows = Vec::new();
    for (id, repo, platform, kind) in targets {
        let repository = &answer["data"][&id];
        if repository["nameWithOwner"] != repo
            || repository["databaseId"] != super::mapping::repository_id(platform, kind)?
        {
            return Err(format!("未能核对 {repo} 身份").into());
        }
        for branch in [Branch::Production, Branch::Test] {
            let value = repository
                .get(format!("v{}", branch.version()))
                .ok_or("构建库查询缺少分支字段")?;
            let target = &value["target"];
            let sha = if value.is_null() {
                None
            } else {
                Some(
                    target["oid"]
                        .as_str()
                        .filter(|s| is_sha(s))
                        .ok_or("工作流分支 SHA 无效")?
                        .to_owned(),
                )
            };
            if target["yaml"]["object"]["isTruncated"] == true {
                return Err(format!("{repo} 工作流内容不完整").into());
            }
            let actual = target["yaml"]["object"]["text"].as_str().map(str::to_owned);
            let extra = target["workflows"]["object"]["entries"]
                .as_array()
                .is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|e| e["name"] != "build.yml" || e["type"] != "blob")
                });
            rows.push(Entry {
                repo: repo.clone(),
                branch,
                sha,
                actual,
                extra,
                expected: branch.render(platform, kind)?,
            });
        }
    }
    Ok(rows)
}

pub(in crate::ci) fn test_heads(
    root: &Path,
    kind: Kind,
    targets: &[String],
) -> Result<Vec<String>> {
    heads(root, kind, targets, Branch::Test)
}

pub(super) fn production_heads(root: &Path, kind: Kind, targets: &[String]) -> Result<Vec<String>> {
    heads(root, kind, targets, Branch::Production)
}

fn heads(root: &Path, kind: Kind, targets: &[String], branch: Branch) -> Result<Vec<String>> {
    let rows = snapshot(root, Some(kind))?;
    let org = owner(REPOSITORY)?;
    targets
        .iter()
        .map(|target| {
            let repo = kind.worker(org, Platform::find(target)?);
            let row = rows
                .iter()
                .find(|r| r.repo == repo && r.branch == branch)
                .ok_or("没有目标构建库")?;
            if !row.current() {
                return Err(row.summary().into());
            }
            row.sha.clone().ok_or("未找到构建入口提交".into())
        })
        .collect()
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = capture(command(root, "git").args(args))?;
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

// 在临时 Git 仓库中构造树，不检出或执行远端内容。只推送显式选择的一个引用。
fn publish(remote: &str, entry: &Entry, parent: &str) -> Result<String> {
    if entry.extra || !is_sha(parent) || entry.sha.as_deref().is_some_and(|sha| sha != parent) {
        return Err("分支头缺失、已变化或包含额外工作流，停止同步".into());
    }
    if entry.current() {
        return Ok(parent.to_owned());
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let name = entry.branch.name();
    let reference = format!("refs/heads/{name}");
    git(root, &["init", "--quiet"])?;
    #[cfg(test)]
    {
        git(root, &["config", "user.name", "CM test"])?;
        git(root, &["config", "user.email", "ci@example.invalid"])?;
        git(root, &["config", "commit.gpgsign", "false"])?;
    }
    git(root, &["remote", "add", "origin", remote])?;
    let from = if entry.sha.is_some() {
        &reference
    } else {
        "refs/heads/main"
    };
    git(
        root,
        &["fetch", "--quiet", "--no-tags", "--depth=1", "origin", from],
    )?;
    if git(root, &["rev-parse", "FETCH_HEAD"])? != parent {
        return Err(format!("{} {name} 已更新，请重新核对", entry.repo).into());
    }
    let paths = git(
        root,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            parent,
            "--",
            ".github/workflows",
        ],
    )?;
    if paths.lines().any(|path| path != WORKFLOW) {
        return Err("检测到额外工作流，停止同步".into());
    }
    git(root, &["read-tree", parent])?;
    fs::write(root.join("template"), &entry.expected)?;
    let blob = git(root, &["hash-object", "-w", "--no-filters", "template"])?;
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            &blob,
            WORKFLOW,
        ],
    )?;
    let tree = git(root, &["write-tree"])?;
    if entry.sha.is_some() && tree == git(root, &["rev-parse", &format!("{parent}^{{tree}}")])? {
        return Ok(parent.to_owned());
    }
    let message = format!("ci: 同步 CM {name} 固定入口");
    let head = git(root, &["commit-tree", &tree, "-p", parent, "-m", &message])?;
    git(
        root,
        &["push", "--quiet", "origin", &format!("{head}:{reference}")],
    )?;
    Ok(head)
}

fn require_matching(rows: &[Entry]) -> Result {
    let drift = rows.iter().filter(|entry| !entry.current()).count();
    if drift == 0 {
        Ok(())
    } else {
        Err(format!("{drift} 个构建库入口与模板不符").into())
    }
}

fn maintenance(action: &str, args: &[String], event: Option<&str>) -> Result<Option<Branch>> {
    match (action, args) {
        ("status" | "diff" | "check", []) => Ok(None),
        ("sync", [_]) if event.is_some() => {
            Err("工作流不能写回模板，请维护者在可信 checkout 显式同步".into())
        }
        ("sync", [flag]) if flag == "--test" => Ok(Some(Branch::Test)),
        ("sync", [flag]) if flag == "--production" => Ok(Some(Branch::Production)),
        _ => Err("用法 workers status|check|diff 或 workers sync --test|--production".into()),
    }
}

pub(in crate::ci) fn run(root: &Path, action: &str, args: &[String]) -> Result {
    if action == "render-musl" {
        let [name, pipeline] = args else {
            return Err("需要 Linux 平台和构建类型".into());
        };
        let platform = Platform::find(name)?;
        if !platform.reference.ends_with("-linux-musl") {
            return Err("仅支持 Linux musl 目标".into());
        }
        let (_, steps) = pipeline.parse::<Kind>()?.templates();
        print!("{}", steps.replace("@PLATFORM@", platform.name));
        return Ok(());
    }
    let event = env::var("GITHUB_EVENT_NAME").ok();
    let selected = maintenance(action, args, event.as_deref())?;
    let rows = snapshot(root, None)?;
    let mut drift = 0;
    for row in &rows {
        if selected.is_some_and(|branch| branch != row.branch) {
            continue;
        }
        println!("{}", row.summary());
        if row.current() {
            continue;
        }
        drift += 1;
        if action == "diff" {
            row.diff()?;
        }
        if selected.is_some() {
            let parent = match &row.sha {
                Some(sha) => sha,
                None if row.branch == Branch::Test => rows
                    .iter()
                    .find(|r| r.repo == row.repo && r.branch == Branch::Production && r.current())
                    .and_then(|r| r.sha.as_ref())
                    .ok_or("没有匹配的正式模板，不能初始化测试入口")?,
                None => return Err("正式分支不存在，不能同步".into()),
            };
            let head = publish(&format!("https://github.com/{}.git", row.repo), row, parent)?;
            println!("{} {} => {head}", row.repo, row.branch.name());
        }
    }
    if action == "check" {
        return require_matching(&rows);
    }
    if let Some(branch) = selected
        && drift != 0
    {
        let after = snapshot(root, None)?;
        for (old, new) in rows.iter().zip(after) {
            if old.repo != new.repo
                || old.branch != new.branch
                || if new.branch == branch {
                    !new.current()
                } else {
                    old.sha != new.sha
                }
            {
                return Err(format!("同步后核对失败 {}", new.summary()).into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_maintenance_selects_one_branch() {
        for event in [
            "pull_request",
            "pull_request_target",
            "workflow_dispatch",
            "push",
        ] {
            for scope in ["--test", "--production"] {
                assert!(maintenance("sync", &[scope.into()], Some(event)).is_err());
            }
        }
        assert!(maintenance("sync", &["--test".into(), "--production".into()], None).is_err());
        assert!(maintenance("sync", &[], None).is_err());
        assert_eq!(
            maintenance("sync", &["--test".into()], None).unwrap(),
            Some(Branch::Test)
        );
        assert_eq!(
            maintenance("sync", &["--production".into()], None).unwrap(),
            Some(Branch::Production)
        );
    }

    #[test]
    fn temporary_remote_isolates_branches_and_no_op_syncs() {
        let remote = crate::ci::plan_fixture();
        let root = remote.path();
        git(root, &["checkout", "--detach"]).unwrap();
        let location = root.to_str().unwrap();
        let main = git(root, &["rev-parse", "main"]).unwrap();
        let mut entry = Entry {
            repo: "CM".into(),
            branch: Branch::Test,
            sha: None,
            expected: "test\n".into(),
            actual: None,
            extra: false,
        };
        assert!(entry.summary().contains("missing-branch"));
        let test = publish(location, &entry, &main).unwrap();
        assert_ne!(main, test);
        assert_eq!(git(root, &["rev-parse", "main"]).unwrap(), main);
        assert_eq!(
            git(root, &["show", &format!("ci-test:{WORKFLOW}")]).unwrap(),
            "test"
        );
        entry.sha = Some(test.clone());
        entry.actual = Some("manual".into());
        assert!(entry.summary().contains("drift"));
        assert!(require_matching(std::slice::from_ref(&entry)).is_err());
        assert_eq!(publish(location, &entry, &test).unwrap(), test);
        entry.actual = Some(entry.expected.clone());
        require_matching(std::slice::from_ref(&entry)).unwrap();
        assert_eq!(publish(location, &entry, &test).unwrap(), test);
        entry.branch = Branch::Production;
        entry.sha = Some(main.clone());
        entry.expected = "prod\n".into();
        let next = publish(location, &entry, &main).unwrap();
        assert_ne!(main, next);
        assert_eq!(git(root, &["rev-parse", "ci-test"]).unwrap(), test);
        assert!(publish(location, &entry, &main).is_err());
        entry.extra = true;
        assert!(publish(location, &entry, &next).is_err());
    }
}
