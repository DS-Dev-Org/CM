// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use std::{env, fs};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::workers::{Kind, owner, release_version};
use super::{PLATFORMS, Platform, Result, command};

pub(super) const BUDGET: u64 = 9_000_000_000;

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Entry {
    id: u64,
    #[serde(rename = "ref")]
    pub(super) reference: String,
    pub(super) key: String,
    created_at: String,
    pub(super) size_in_bytes: u64,
}

fn rest(root: &Path, method: &str, path: &str) -> Result<Value> {
    let token = env::var("GH_TOKEN").or_else(|_| env::var("GITHUB_TOKEN"))?;
    if token.is_empty() || token.contains(['\r', '\n']) {
        return Err("GitHub API 令牌为空或格式错误".into());
    }
    let mut child = command(root, "curl")
        .args([
            "--disable",
            "--proto",
            "=https",
            "--silent",
            "--show-error",
            "--max-time",
            "45",
            "--retry",
            "2",
            "--header",
            "@-",
            "--write-out",
            "\n%{http_code}",
            "--request",
            method,
        ])
        .arg(format!("https://api.github.com/{path}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    writeln!(
        child.stdin.take().ok_or("curl 标准输入不可用")?,
        "Accept: application/vnd.github+json\nAuthorization: Bearer {token}"
    )?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(format!(
            "{method} {path}：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let stdout = std::str::from_utf8(&output.stdout)?;
    let (body, status) = stdout.rsplit_once('\n').ok_or("GitHub API 缺少状态码")?;
    match (method, status) {
        ("GET", "200") => Ok(serde_json::from_str(body)?),
        ("DELETE", "204" | "404") => Ok(Value::Null),
        _ => Err(format!("{method} {path} 返回 HTTP {status}：{}", body.trim()).into()),
    }
}

pub(super) fn entries(root: &Path, repo: &str) -> Result<Vec<Entry>> {
    let mut all = Vec::new();
    for page in 1.. {
        let mut reply = rest(
            root,
            "GET",
            &format!("repos/{repo}/actions/caches?per_page=100&page={page}"),
        )?;
        let page: Vec<Entry> = serde_json::from_value(reply["actions_caches"].take())?;
        let last = page.len() < 100;
        all.extend(page);
        if last {
            break;
        }
    }
    Ok(all)
}

fn remove(root: &Path, repo: &str, entries: &[&Entry]) -> Result {
    for entry in entries {
        rest(
            root,
            "DELETE",
            &format!("repos/{repo}/actions/caches/{}", entry.id),
        )?;
    }
    Ok(())
}

fn key_parts<'a>(key: &'a str, platform: &str) -> Option<(&'a str, Option<&'a str>)> {
    let key = key.strip_prefix("cm-")?;
    if let Some((generation, key)) = key.split_once("-sccache-") {
        let suffix = key.strip_prefix(platform)?.strip_prefix('-')?;
        let (toolchain, suffix) = suffix.split_once('-')?;
        let (suffix, attempt) = suffix.rsplit_once('-')?;
        let (line, id) = suffix.rsplit_once('-')?;
        generation_number(generation)?;
        release_version(toolchain).then_some(())?;
        id.parse::<u64>().ok()?;
        attempt.parse::<u64>().ok()?;
        return Some((generation, Some(line)));
    }
    let (generation, key) = key.split_once("-deps-")?;
    generation_number(generation)?;
    let hash = key.strip_prefix(platform)?.strip_prefix('-')?;
    (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some((generation, None))
}

fn generation_number(generation: &str) -> Option<u64> {
    generation.strip_prefix('g')?.parse().ok()
}

fn older_snapshot<'a>(
    cache: &'a [Entry],
    current: &Entry,
    platform: &str,
) -> Result<Vec<&'a Entry>> {
    let (generation, Some(line)) = key_parts(&current.key, platform).ok_or("无效的快照键")?
    else {
        return Err("修剪需要本次运行保存的 sccache 快照".into());
    };
    let generation = generation_number(generation);
    Ok(cache
        .iter()
        .filter(|entry| {
            entry.reference == current.reference
                && (&entry.created_at, entry.id) < (&current.created_at, current.id)
                && key_parts(&entry.key, platform).is_some_and(|(other_gen, other_line)| {
                    let other_gen = generation_number(other_gen);
                    other_line == Some(line) && other_gen <= generation
                        || other_line.is_none() && other_gen < generation && line == "main"
                })
        })
        .collect())
}

fn run_key(plan: &Value) -> Result<String> {
    let prefix = plan["cache"]["sccache"]["key_prefix"]
        .as_str()
        .ok_or("计划缺少快照键")?;
    let id: u64 = env::var("GITHUB_RUN_ID")?.parse()?;
    let attempt: u64 = env::var("GITHUB_RUN_ATTEMPT")?.parse()?;
    Ok(format!("{prefix}{id}-{attempt}"))
}

fn prune_run(root: &Path) -> Result {
    let plan: Value = serde_json::from_str(&env::var("CM_PLAN")?)?;
    if plan["schema"] != 1 || plan["pipeline"] != "sccache" || plan["cache"]["write"] != true {
        return Err("本次运行没有 sccache 快照写入许可".into());
    }
    let platform = Platform::find(plan["platform"].as_str().ok_or("计划缺少平台")?)?;
    let repo = env::var("GITHUB_REPOSITORY")?;
    if repo != Kind::Standard.worker(owner(&repo)?, platform) {
        return Err("仓库与 sccache 派发计划不符".into());
    }
    let reference = env::var("GITHUB_REF")?;
    let key = run_key(&plan)?;
    for attempt in 0..6 {
        let cache = entries(root, &repo)?;
        if let Some(current) = cache
            .iter()
            .find(|entry| entry.key == key && entry.reference == reference)
        {
            let older = older_snapshot(&cache, current, platform.name)?;
            let path = root.join(super::build::REPORT);
            if path.is_file() && !older.is_empty() {
                let mut report: Value = serde_json::from_slice(&fs::read(&path)?)?;
                report["previous_snapshots"] = serde_json::to_value(&older)?;
                super::build::save_report(root, &report)?;
            }
            remove(root, &repo, &older)?;
            println!("本次快照已保存，修剪了 {} 项缓存", older.len());
            return Ok(());
        }
        if attempt < 5 {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    Err("GitHub 尚未列出本次快照，原有条目保留".into())
}

pub(super) fn restore(matched: &str, primary: &str, size: Option<u64>) -> Value {
    let status = if matched.is_empty() {
        "miss"
    } else if matched == primary {
        "exact"
    } else {
        "prefix"
    };
    json!({"status": status, "key": (!matched.is_empty()).then_some(matched), "bytes": size})
}

fn save(write: bool, exact: bool, outcome: &str, size: Option<u64>, primary: &str) -> Value {
    let (status, reason) = match (write, exact, outcome, size) {
        (false, _, _, _) => ("not_allowed", "派发计划只读"),
        (true, true, _, _) => ("exists", "已恢复相同键"),
        (true, false, "skipped" | "", _) => ("guarded", "编译失败或未执行"),
        (true, false, "success", Some(_)) => ("saved", ""),
        (true, false, _, _) => ("error", "保存失败或 GitHub 尚未列出条目"),
    };
    json!({"status": status, "reason": reason, "key": primary, "bytes": size})
}

pub(super) fn cache_count(stats: &Value, name: &str) -> Option<u64> {
    let counts = stats.get(name)?.get("counts")?.as_object()?;
    Some(counts.values().filter_map(Value::as_u64).sum())
}

pub(super) fn record_worker(root: &Path, plan: Option<&Value>, report: &mut Value) -> Result {
    let (Some(plan), Ok(deps)) = (plan, env::var("CM_DEPS_KEY")) else {
        return Ok(());
    };
    let repo = env::var("GITHUB_REPOSITORY")?;
    owner(&repo)?;
    let reference = env::var("GITHUB_REF")?;
    let write = plan["cache"]["write"] == true;
    // 测试步骤不持有查询令牌。恢复键来自只读 action，完整作业时间由调度器在结束后取得。
    let isolated = matches!(plan["schema"].as_u64(), Some(2 | 3));
    let cache = if isolated {
        Vec::new()
    } else {
        entries(root, &repo).unwrap_or_else(|error| {
            eprintln!("读取缓存条目大小失败：{error}");
            Vec::new()
        })
    };
    let size = |key: &str, current_ref: bool| {
        cache
            .iter()
            .filter(|entry| entry.key == key)
            .filter(|entry| {
                entry.reference == reference || !current_ref && entry.reference == "refs/heads/main"
            })
            .max_by_key(|entry| (entry.reference == reference, entry.id))
            .map(|entry| entry.size_in_bytes)
    };
    let deps_matched = env::var("CM_DEPS_MATCHED").unwrap_or_default();
    report["restore"]["deps"] = restore(&deps_matched, &deps, size(&deps_matched, false));
    report["save"]["deps"] = save(
        write,
        deps_matched == deps,
        &env::var("CM_DEPS_SAVE").unwrap_or_default(),
        size(&deps, true),
        &deps,
    );
    if plan["pipeline"] == "sccache" || plan["pipeline"] == "standard" {
        let key = run_key(plan)?;
        let matched = env::var("CM_SCCACHE_MATCHED").unwrap_or_default();
        let restored_size = size(&matched, false).or_else(|| {
            report["previous_snapshots"].as_array()?.iter()
                .find(|entry| entry["key"] == matched && entry["ref"] == reference)?
                ["size_in_bytes"].as_u64()
        });
        report["restore"]["sccache"] = restore(&matched, &key, restored_size);
        report["save"]["sccache"] = save(
            write,
            matched == key,
            &env::var("CM_SCCACHE_SAVE").unwrap_or_default(),
            size(&key, true),
            &key,
        );
        let stats = &report["sccache"]["stats"];
        if let (Some(hits), Some(misses)) = (
            cache_count(stats, "cache_hits"),
            cache_count(stats, "cache_misses"),
        ) && hits + misses > 0
        {
            report["sccache"]["hit_rate"] = json!(hits as f64 / (hits + misses) as f64);
        }
    }
    if isolated {
        report["job_steps_source"] = json!("controller");
        return Ok(());
    }
    let id: u64 = env::var("GITHUB_RUN_ID")?.parse()?;
    let attempt: u64 = env::var("GITHUB_RUN_ATTEMPT")?.parse()?;
    let path = format!("repos/{repo}/actions/runs/{id}/attempts/{attempt}/jobs");
    match rest(root, "GET", &path) {
        Ok(mut jobs) => {
            if let Some(steps) = jobs.pointer_mut("/jobs/0/steps") {
                report["job_steps"] = steps.take();
            }
        }
        Err(error) => eprintln!("读取作业步骤耗时失败：{error}"),
    }
    Ok(())
}

fn select<'a>(
    cache: &'a [Entry],
    platform: &str,
    generation: Option<&str>,
    line: Option<&str>,
) -> Vec<&'a Entry> {
    cache
        .iter()
        .filter(|entry| {
            key_parts(&entry.key, platform).is_some_and(|(entry_gen, entry_line)| {
                generation.is_none_or(|target| entry_gen == target)
                    && line.is_none_or(|target| entry_line == Some(target))
            })
        })
        .collect()
}

pub(super) fn run(root: &Path, args: &[String]) -> Result {
    match args {
        [command, flag, count] if command == "compare" && flag == "--last" => {
            return super::reports::compare(root, count.parse()?);
        }
        [command, files @ ..] if command == "summary" && !files.is_empty() => {
            return super::reports::summarize(files);
        }
        _ => {}
    }
    let (command, options) = args
        .split_first()
        .ok_or("cache 需要 list、usage、prune 或 compare")?;
    if command == "prune" && options == ["--this-run"] {
        return prune_run(root);
    }
    let mut platform = None;
    let mut generation = None;
    let mut line = None;
    let mut yes = false;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--platform" => {
                platform = Some(Platform::find(options.next().ok_or("--platform 缺少值")?)?)
            }
            "--generation" if command == "prune" => {
                generation = Some(options.next().ok_or("--generation 缺少值")?.as_str())
            }
            "--line" if command == "prune" => {
                line = Some(options.next().ok_or("--line 缺少值")?.replace('/', "-"))
            }
            "--yes" if command == "prune" => yes = true,
            _ => return Err(format!("无效的缓存选项 {option}").into()),
        }
    }
    if !["list", "usage", "prune"].contains(&command.as_str()) {
        return Err(format!("未知缓存命令 {command}").into());
    }
    if yes && platform.is_none() && generation.is_none() && line.is_none() {
        return Err("清理需指定 --platform、--line 或 --generation".into());
    }
    let source = env::var("GITHUB_REPOSITORY")?;
    let org = owner(&source)?;
    for platform in platform.map_or(PLATFORMS, std::slice::from_ref) {
        for kind in [Kind::Standard, Kind::Mbx] {
            let repo = kind.worker(org, platform);
            match command.as_str() {
                "list" => println!(
                    "{}",
                    json!({"repository": repo, "entries": entries(root, &repo)?})
                ),
                "usage" => {
                    let usage = rest(root, "GET", &format!("repos/{repo}/actions/cache/usage"))?;
                    let bytes = usage["active_caches_size_in_bytes"]
                        .as_u64()
                        .ok_or("GitHub 未返回缓存用量")?;
                    println!(
                        "{}",
                        json!({"repository": repo, "bytes": bytes, "over_budget": bytes > BUDGET})
                    );
                }
                "prune" if kind == Kind::Standard => {
                    let cache = entries(root, &repo)?;
                    let entries = select(&cache, platform.name, generation, line.as_deref());
                    let bytes: u64 = entries.iter().map(|entry| entry.size_in_bytes).sum();
                    println!(
                        "{}",
                        json!({"repository": repo, "entries": entries, "bytes": bytes, "delete": yes})
                    );
                    if yes {
                        remove(root, &repo, &entries)?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, key: &str, reference: &str) -> Entry {
        serde_json::from_value(json!({
            "id": id,
            "ref": reference,
            "key": key,
            "created_at": "2026-12-12T01:00:00Z",
            "size_in_bytes": 100,
        }))
        .unwrap()
    }

    #[test]
    fn selects_only_the_older_snapshots_in_the_same_worker_ref_and_line() {
        let main = "refs/heads/main";
        let current = entry(
            11986069981,
            "cm-g2-sccache-linux-x64-1.95.0-main-48855240513-1",
            main,
        );
        let cache = [
            entry(
                11985633399,
                "cm-g1-sccache-linux-x64-1.94.0-main-48847458401-1",
                main,
            ),
            entry(2, "cm-g2-sccache-linux-x64-1.95.0-release-0.174-20-1", main),
            entry(
                3,
                "cm-g2-sccache-linux-x64-1.95.0-main-30-1",
                "refs/heads/validation",
            ),
            entry(4, &format!("cm-g2-deps-linux-x64-{}", "a".repeat(64)), main),
            entry(5, &format!("cm-g1-deps-linux-x64-{}", "b".repeat(64)), main),
            entry(
                11986069982,
                "cm-g2-sccache-linux-x64-1.95.0-main-48855240514-1",
                main,
            ),
            entry(8, "sccache-v1-a1b2c3-102-1", main),
        ];
        let ids = |entries: Vec<&Entry>| entries.iter().map(|entry| entry.id).collect::<Vec<_>>();
        assert_eq!(
            ids(older_snapshot(&cache, &current, "linux-x64").unwrap()),
            [11985633399, 5]
        );
        assert_eq!(
            ids(select(&cache, "linux-x64", Some("g1"), Some("main"))),
            [11985633399]
        );
        assert_eq!(
            ids(select(&cache, "linux-x64", Some("g2"), None)),
            [2, 3, 4, 11986069982]
        );
    }

    #[test]
    fn cache_step_success_requires_a_visible_entry() {
        assert_eq!(
            save(true, false, "success", None, "snapshot")["status"],
            "error"
        );
        assert_eq!(
            save(true, false, "success", Some(100), "snapshot")["status"],
            "saved"
        );
        assert_eq!(
            save(false, false, "skipped", None, "snapshot")["status"],
            "not_allowed"
        );
        assert_eq!(
            save(true, false, "skipped", None, "snapshot")["status"],
            "guarded"
        );
    }
}
