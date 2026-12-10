// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::{Result, git};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use toml::Value;

type Exceptions = BTreeSet<(String, String, Option<usize>)>;

fn exceptions(path: &Path) -> Result<Exceptions> {
    let mut entries = BTreeSet::new();
    for (index, line) in fs::read_to_string(path)?.lines().enumerate() {
        if !line.starts_with('|') {
            continue;
        }
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        match cells.as_slice() {
            ["补丁", "文件", "起始行", "原因"] | ["---", "---", "---", "---"] => {}
            [patch, file, at, reason]
                if patch.ends_with(".patch")
                    && !file.is_empty()
                    && !reason.is_empty()
                    && *reason != "---" =>
            {
                let line = if *at == "*" && *file == "codex-rs/Cargo.lock" {
                    None
                } else {
                    Some(at.parse().map_err(|_| {
                        format!("{}:{} 补丁例外起始行无效", path.display(), index + 1)
                    })?)
                };
                if !entries.insert((patch.to_string(), file.to_string(), line)) {
                    return Err(format!("{}:{} 重复登记补丁例外", path.display(), index + 1).into());
                }
            }
            _ => return Err(format!("{}:{} 补丁例外缺少字段", path.display(), index + 1).into()),
        }
    }
    Ok(entries)
}

fn strip_cm_dependencies(manifest: &mut toml::Table) {
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(values) = manifest.get_mut(key).and_then(Value::as_table_mut) {
            values.retain(|name, _| !name.starts_with("cm-"));
            if values.is_empty() {
                manifest.remove(key);
            }
        }
    }
}

fn manifest_changes(repo: &Path, parent: &str, commit: &str, path: &str) -> Result<bool> {
    let read = |rev: &str| -> Result<toml::Table> {
        let bytes = git(repo, ["show", &format!("{rev}:{path}")])?;
        Ok(toml::from_str(&String::from_utf8(bytes)?)?)
    };
    let (mut before, mut after) = match (read(parent), read(commit)) {
        (Ok(before), Ok(after)) if before != after => (before, after),
        _ => return Ok(false),
    };
    for manifest in [&mut before, &mut after] {
        strip_cm_dependencies(manifest);
        if let Some(workspace) = manifest.get_mut("workspace").and_then(Value::as_table_mut) {
            workspace.remove("members");
            strip_cm_dependencies(workspace);
        }
        if let Some(targets) = manifest.get_mut("target").and_then(Value::as_table_mut) {
            targets.retain(|_, value| {
                if let Some(target) = value.as_table_mut() {
                    strip_cm_dependencies(target);
                    !target.is_empty()
                } else {
                    true
                }
            });
            if targets.is_empty() {
                manifest.remove("target");
            }
        }
    }
    Ok(before == after)
}

fn hook_added(line: &str) -> bool {
    let Some(code) = line.strip_prefix('+') else {
        return false;
    };
    let code = code.split_once("//").map_or(code, |(before, _)| before);
    code.match_indices("cm_codex::").any(|(offset, _)| {
        if code[..offset].bytes().filter(|&byte| byte == b'"').count() % 2 != 0 {
            return false;
        }
        let call = &code[offset + "cm_codex::".len()..];
        let end = call.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | ':')));
        end.is_some_and(|end| end > 0 && call[end..].trim_start().starts_with('('))
    })
}

fn check_diff(diff: &str, mut permitted: impl FnMut(usize) -> bool) -> Result<()> {
    let mut hunk = None;
    for line in diff.lines() {
        if line.starts_with("@@ ") {
            if let Some((start, false)) = hunk
                && !permitted(start)
            {
                return Err(start.to_string().into());
            }
            let range = line
                .split_ascii_whitespace()
                .nth(2)
                .ok_or("无效的 hunk 范围")?;
            let range = range.trim_start_matches('+');
            let start = range.split_once(',').map_or(range, |(first, _)| first);
            hunk = Some((start.parse()?, false));
        } else if let Some((_, valid)) = hunk.as_mut() {
            *valid |= hook_added(line);
        }
    }
    match hunk {
        Some((start, false)) if !permitted(start) => Err(start.to_string().into()),
        None if !permitted(0) => Err("0".into()),
        _ => Ok(()),
    }
}

pub(super) fn check(
    repo: &Path,
    base: &str,
    series: &[String],
    exception_path: &Path,
) -> Result<()> {
    let exceptions = exceptions(exception_path)?;
    let mut used = BTreeSet::new();
    let commits = String::from_utf8(git(
        repo,
        ["rev-list", "--reverse", &format!("{base}..HEAD")],
    )?)?;
    if commits.lines().count() != series.len() {
        return Err("补丁和集成提交数量不同".into());
    }
    for (commit, patch) in commits.lines().zip(series) {
        let parent = format!("{commit}^");
        let paths = git(
            repo,
            [
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "--no-renames",
                "-r",
                "-z",
                &parent,
                commit,
            ],
        )?;
        for path in String::from_utf8(paths)?
            .split('\0')
            .filter(|path| !path.is_empty())
        {
            let whole_file = (patch.clone(), path.to_owned(), None);
            if exceptions.contains(&whole_file) {
                used.insert(whole_file);
                continue;
            }
            if (path == "Cargo.toml" || path.ends_with("/Cargo.toml"))
                && manifest_changes(repo, &parent, commit, path)?
            {
                continue;
            }
            let diff = String::from_utf8(git(
                repo,
                [
                    "--literal-pathspecs",
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--unified=0",
                    &parent,
                    commit,
                    "--",
                    path,
                ],
            )?)?;
            check_diff(&diff, |start| {
                let key = (patch.clone(), path.to_owned(), Some(start));
                exceptions.contains(&key) && used.insert(key)
            })
            .map_err(|start| format!("{path}:{start} 不符合钩子规则（{patch}）"))?;
        }
    }
    if let Some((patch, file, line)) = exceptions.difference(&used).next() {
        let line = line.map_or_else(|| "*".to_owned(), |line| line.to_string());
        return Err(format!("补丁例外没有对应的 hunk {patch} {file}:{line}").into());
    }
    Ok(())
}
