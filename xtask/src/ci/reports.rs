// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::cache::{self, BUDGET, cache_count};
use super::workers::{Dispatch, WorkerRun, api, owner};
use super::{PLATFORMS, Result, capture, command};

const RESULTS: &str = "ci-cache-results.json";
const REPORT: &str = "cache-report.json";

#[derive(Deserialize, Serialize)]
struct RunResult {
    #[serde(flatten)]
    worker: WorkerRun,
    bytes: Option<u64>,
    report: Option<Value>,
}

#[derive(Deserialize, Serialize)]
struct Batch {
    sha: String,
    pipeline: String,
    trigger: String,
    runs: Vec<RunResult>,
}

fn download<T: DeserializeOwned>(
    root: &Path,
    repo: &str,
    id: u64,
    artifact: &str,
    filename: &str,
) -> Result<T> {
    let dir = tempfile::tempdir()?;
    capture(
        command(root, "gh")
            .args([
                "run",
                "download",
                &id.to_string(),
                "--repo",
                repo,
                "--name",
                artifact,
                "--dir",
            ])
            .arg(dir.path()),
    )?;
    Ok(serde_json::from_slice(&fs::read(
        dir.path().join(filename),
    )?)?)
}

fn mbx_restore_log(log: &str) -> Option<&str> {
    log.lines().find_map(|line| {
        if line.trim_end().ends_with("No mbx cache found") {
            Some("")
        } else {
            line.split_once("Restored mbx cache from ")
                .map(|(_, key)| key.trim())
                .filter(|key| !key.is_empty())
        }
    })
}

fn mbx_results(
    root: &Path,
    repo: &str,
    job: Option<u64>,
    report: &mut Value,
    reference: &str,
    success: bool,
) -> Result {
    let entries = cache::entries(root, repo)?;
    let mbx = &report["mbx"];
    let key = mbx["cache_key"].as_str().unwrap_or("").to_owned();
    let exact = mbx["cache_hit"] == true;
    let size = |key: &str, current_ref: bool| {
        entries
            .iter()
            .filter(|entry| entry.key == key)
            .filter(|entry| {
                entry.reference == reference || !current_ref && entry.reference == "refs/heads/main"
            })
            .max_by_key(|entry| entry.reference == reference)
            .map(|entry| entry.size_in_bytes)
    };
    let bytes = size(&key, true);
    let result = if report["cache_write"] == false || mbx["cache_save_eligible"] == false {
        "not_allowed"
    } else if exact {
        "exists"
    } else if success && bytes.is_some() {
        "saved"
    } else if !success {
        "guarded"
    } else {
        "error"
    };
    report["save"]["mbx"] = json!({
        "status": result,
        "reason": mbx["cache_save_reason"],
        "key": key,
        "bytes": bytes,
    });
    let restore = if exact {
        Some(cache::restore(&key, &key, size(&key, false)))
    } else if let Some(job) = job {
        let log = capture(command(root, "gh").args([
            "api",
            "--allow-escape-sequences",
            &format!("repos/{repo}/actions/jobs/{job}/logs"),
        ]))?;
        mbx_restore_log(&String::from_utf8_lossy(&log.stdout))
            .map(|matched| cache::restore(matched, &key, size(matched, false)))
    } else {
        None
    };
    if let Some(restore) = restore {
        report["restore"]["mbx"] = restore;
    }
    Ok(())
}

fn suites_complete(plan: &Value, report: &Value) -> bool {
    let (Some(names), Some(rows)) = (plan["suites"].as_array(), report["suites"].as_object())
    else {
        return false;
    };
    let mut required = std::collections::BTreeSet::new();
    for name in names {
        match name.as_str() {
            Some("model-io") => {
                required.extend(["resume", "tools"]);
                if !plan["platform"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("windows-"))
                {
                    required.extend(["translation", "budget"]);
                }
            }
            Some(name)
                if name != "artifact-probe"
                    && include_str!("suites.txt").lines().any(|s| s == name) =>
            {
                required.insert(name);
            }
            _ => return false,
        }
    }
    !required.is_empty()
        && rows.len() == required.len()
        && required.into_iter().all(|name| {
            let row = &report["suites"][name];
            let source = &row["source"];
            row["status"] == "passed"
                && row["fingerprint"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && row["inputs"]["case"] == name
                && row["inputs"]["binaries"]["host"] == report["programs"]["host"]["sha256"]
                && match row["action"].as_str() {
                    Some("executed") => source.is_null(),
                    Some("reused") => {
                        plan["purpose"] == "pr"
                            && plan["reuse"] == "auto"
                            && source["sha"]
                                .as_str()
                                .is_some_and(super::plan::candidate::is_sha)
                            && ["run", "attempt", "id"]
                                .iter()
                                .all(|key| source[key].as_u64().is_some_and(|n| n > 0))
                            && source["digest"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("sha256:") && s.len() == 71)
                    }
                    _ => false,
                }
        })
}

pub(super) fn test_stages_complete(plan: &Value, report: &Value) -> bool {
    let Some(stages) = plan["stages"].as_array() else {
        return false;
    };
    matches!(plan["schema"].as_u64(), Some(2 | 3))
        && ((plan["worker"]["branch"] == "ci-test"
            && matches!(
                plan["purpose"].as_str(),
                Some("pr" | "manual" | "compare" | "mbx-upgrade")
            ))
            || (plan["purpose"] == "push" && super::plan::candidate::read_only_entry(plan)))
        && plan["source"]["sha"] == report["sha"]
        && plan["platform"] == report["platform"]
        && plan["worker"] == report["worker"]
        && plan["dispatch"] == report["dispatch"]
        && report["manifest_sha256"]
            .as_str()
            .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        && report["programs"].as_object().is_some_and(|m| {
            (m.contains_key("host")
                || ((plan["role"] == "produce"
                    || (super::build::workspace_only(plan) && report["workspace_only"] == true))
                    && !m.is_empty()
                    && plan["units"]
                        .as_object()
                        .is_some_and(|u| u.keys().eq(m.keys()))))
                && m.values()
                    .all(|v| v["sha256"].is_string() && v["fingerprint"].is_string())
        })
        && stages.iter().any(|s| s == "compile")
        && (!stages.iter().any(|s| s == "test") || report["tests"] == "passed")
        && (!stages.iter().any(|s| s == "smoke") || suites_complete(plan, report))
        && stages.iter().all(|s| {
            s.as_str()
                .is_some_and(|name| name == "report" || report["steps"][name]["status"] == "passed")
        })
}

fn has_package(items: &Value, platform: &str, run: u64) -> bool {
    let Some([artifact]) = items["artifacts"].as_array().map(Vec::as_slice) else {
        return false;
    };
    items["total_count"] == 1
        && artifact["name"] == format!("cm-{platform}")
        && artifact["workflow_run"]["id"] == run
        && artifact["expired"] == false
        && artifact["id"].as_u64().is_some_and(|n| n > 0)
        && artifact["size_in_bytes"].as_u64().is_some_and(|n| n > 0)
}

pub(super) fn record_dispatch(root: &Path, state: Dispatch) -> Result {
    let reference = format!("refs/heads/{}", state.reference);
    let mut passed = true;
    let results = root.join("target/ci-main-results.json");
    let trial: Option<Value> = if state.pipeline == "mbx"
        && state.trigger == "push"
        && state.reference == "main"
        && results.is_file()
    {
        Some(serde_json::from_slice(&fs::read(results)?)?)
    } else {
        None
    };
    let mut runs = Vec::with_capacity(state.runs.len());
    for worker in state.runs {
        let success = worker.conclusion.as_deref() == Some("success");
        passed &= success;
        let usage = format!("repos/{}/actions/cache/usage", worker.repo);
        let bytes = match api(root, &usage) {
            Ok(value) => value["active_caches_size_in_bytes"].as_u64(),
            Err(error) => {
                eprintln!("{} 缓存用量：{error}", worker.repo);
                None
            }
        };
        passed &= bytes.is_some();
        if let Some(data) = &trial {
            let current = &data["experiments"][&worker.platform];
            let receipt = &data["deliveries"][&worker.platform];
            let valid = success
                && data["pending"] == false
                && data["dispatch"] == current["dispatch"]
                && current["sha"] == state.sha
                && current["platform"] == worker.platform
                && current["pipeline"] == "mbx"
                && current["mbx"]["version"].as_str() == state.version.as_deref()
                && current["experiment"]["purpose"] == "verification-only"
                && current["package_run"].as_u64() == worker.id
                && receipt["id"] == current["package_run"]
                && receipt["repository"] == worker.repo
                && receipt["verified"] == true;
            passed &= valid;
            runs.push(RunResult {
                worker,
                bytes,
                report: valid.then(|| current.clone()),
            });
            continue;
        }
        let mut report = None;
        if let Some(id) = worker.id
            && worker.conclusion.is_some()
        {
            match download::<Value>(root, &worker.repo, id, "cache-report", REPORT) {
                Ok(mut build)
                    if build["sha"] == state.sha
                        && build["platform"] == worker.platform
                        && build["pipeline"] == state.pipeline
                        && build["trigger"] == state.trigger =>
                {
                    let job = match api(
                        root,
                        &format!("repos/{}/actions/runs/{id}/jobs", worker.repo),
                    ) {
                        Ok(mut data) => {
                            let jobs = data["jobs"].as_array_mut().ok_or("缺少构建作业列表")?;
                            let compile = jobs.iter().find(|job| job["name"] == "build");
                            let id = compile.and_then(|j| j["id"].as_u64());
                            if let Some(native) = jobs.iter().find(|j| j["name"] == "native-smoke")
                                && native["conclusion"] != "skipped"
                            {
                                build["native_job"] = native["html_url"].clone();
                                passed &= native["conclusion"] == "success";
                            }
                            build["job_steps"] = Value::Array(
                                jobs.iter_mut()
                                    .flat_map(|j| {
                                        j["steps"].take().as_array().cloned().unwrap_or_default()
                                    })
                                    .collect(),
                            );
                            id
                        }
                        Err(error) => {
                            eprintln!("{} 作业步骤：{error}", worker.repo);
                            None
                        }
                    };
                    if let Some(version) = &state.version {
                        passed &= build["mbx"]["version"] == version.as_str();
                        if state.trigger == "mbx-upgrade" {
                            passed &= build["tests"] == "passed"
                                && build["steps"]["smoke"]["status"] == "passed";
                        }
                        if let Err(error) =
                            mbx_results(root, &worker.repo, job, &mut build, &reference, success)
                        {
                            eprintln!("{} mbx 缓存条目：{error}", worker.repo);
                        }
                    } else if success && build["steps"]["package"]["status"] == "passed" {
                        let artifact = format!(
                            "repos/{}/actions/runs/{id}/artifacts?name=cm-{}",
                            worker.repo, worker.platform
                        );
                        if !api(root, &artifact)
                            .is_ok_and(|value| has_package(&value, &worker.platform, id))
                        {
                            eprintln!("{} 缺少对应的 CM 产物", worker.repo);
                            passed = false;
                        }
                    }
                    if success {
                        passed &= (build["steps"]["compile"]["status"] == "passed"
                            || (state.trigger == "push"
                                && state.reference == "main"
                                && state.pipeline == "sccache"
                                && build["steps"]["compile"]["status"] == "inherited"
                                && build["compile_counts"]["host"] == 0
                                && build["test_starts"] == 0
                                && build["evidence"].is_object()
                                && build["request"].is_string()))
                            && (state.trigger == "warmup"
                                || state.pipeline == "mbx"
                                || build["steps"]["package"]["status"] == "passed");
                    }
                    report = Some(build);
                }
                Ok(_) => eprintln!("{} 的缓存报告与派发计划不符", worker.repo),
                Err(error) => eprintln!("{} 缓存报告：{error}", worker.repo),
            }
        }
        passed &= report.is_some();
        runs.push(RunResult {
            worker,
            bytes,
            report,
        });
    }
    let batch = Batch {
        sha: state.sha,
        pipeline: state.pipeline,
        trigger: state.trigger,
        runs,
    };
    let mut output = tempfile::NamedTempFile::new_in(root.join("target"))?;
    serde_json::to_writer_pretty(&mut output, &batch)?;
    output.persist(root.join("target").join(RESULTS))?;
    table(&[batch])?;
    if passed {
        Ok(())
    } else {
        Err("部分构建库未完成或验证失败".into())
    }
}

fn table(batches: &[Batch]) -> Result {
    let mut summary: Box<dyn Write> = if let Ok(path) = env::var("GITHUB_STEP_SUMMARY") {
        Box::new(OpenOptions::new().append(true).open(path)?)
    } else {
        Box::new(std::io::stdout().lock())
    };
    let first = &batches[0];
    if batches
        .iter()
        .any(|batch| batch.sha != first.sha || batch.trigger != first.trigger)
    {
        return Err("缓存报告来自不同的派发".into());
    }
    writeln!(summary, "CM 源码 `{}` · {}\n", first.sha, first.trigger)?;
    writeln!(
        summary,
        "| 平台 | 流水线 | 运行 | Worker SHA | 作业 | 总秒数 | 编译秒数 | 命中 / 未命中 / 绕过 | 恢复 | 保存 | 工作区测试 | Host 冒烟 | 库用量（字节） |"
    )?;
    writeln!(
        summary,
        "| --- | --- | --- | --- | --- | ---: | ---: | --- | --- | --- | --- | --- | ---: |"
    )?;
    for platform in PLATFORMS {
        for batch in batches {
            let Some(row) = batch
                .runs
                .iter()
                .find(|row| row.worker.platform == platform.name)
            else {
                continue;
            };
            let run = &row.worker;
            let link = run.id.map_or_else(
                || "–".to_owned(),
                |id| format!("[{id}](https://github.com/{}/actions/runs/{id})", run.repo),
            );
            let report = row.report.as_ref().unwrap_or(&Value::Null);
            let stage = &report["steps"]["compile"];
            let number = |value: Option<u64>| {
                value.map_or_else(|| "–".to_owned(), |value| value.to_string())
            };
            let (hits, misses, bypasses) = if batch.pipeline == "mbx" {
                let compilations = &report["mbx"]["compilations"];
                (
                    compilations["hits"].as_u64(),
                    compilations["misses"].as_u64(),
                    compilations["bypasses"].as_u64(),
                )
            } else {
                let stats = &report["sccache"]["stats"];
                (
                    cache_count(stats, "cache_hits"),
                    cache_count(stats, "cache_misses"),
                    stats["requests_not_cacheable"].as_u64(),
                )
            };
            let pipeline = batch.pipeline.as_str();
            let cache_tool = report["mbx"]["version"].as_str().map_or_else(
                || pipeline.to_owned(),
                |version| format!("{pipeline} {version}"),
            );
            let bytes = row.bytes.map_or_else(
                || "–".to_owned(),
                |bytes| {
                    if bytes > BUDGET {
                        format!("{bytes} ⚠️ 超过 9 GB")
                    } else {
                        bytes.to_string()
                    }
                },
            );
            writeln!(
                summary,
                "| {} | {cache_tool} | {link} | `{}` | {} | {} | {} | {} / {} / {} | {} | {} | {} | {} | {bytes} |",
                run.platform,
                run.worker_sha.as_deref().unwrap_or("–"),
                run.conclusion.as_deref().unwrap_or("等待超时"),
                run.seconds
                    .map_or_else(|| "–".to_owned(), |value| value.to_string()),
                stage["seconds"]
                    .as_f64()
                    .map_or_else(|| "–".to_owned(), |value| format!("{value:.1}")),
                number(hits),
                number(misses),
                number(bypasses),
                report["restore"][pipeline]["status"]
                    .as_str()
                    .unwrap_or("–"),
                report["save"][pipeline]["status"].as_str().unwrap_or("–"),
                report["tests"].as_str().unwrap_or("–"),
                report["steps"]["smoke"]["status"].as_str().unwrap_or("–"),
            )?;
        }
    }
    Ok(())
}

pub(super) fn summarize(files: &[String]) -> Result {
    let mut batches = files
        .iter()
        .map(|file| Ok(serde_json::from_slice::<Batch>(&fs::read(file)?)?))
        .collect::<Result<Vec<_>>>()?;
    batches.sort_by(|left, right| right.pipeline.cmp(&left.pipeline));
    table(&batches)
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    let right = *values.get(middle)?;
    Some(if values.len().is_multiple_of(2) {
        (values[middle - 1] + right) / 2.0
    } else {
        right
    })
}

fn warm_seconds(rows: &[&RunResult], pipeline: &str) -> Option<f64> {
    median(
        rows.iter()
            .filter_map(|row| {
                let report = row.report.as_ref()?;
                if report["compile_counts"]["host"] == 0
                    || report["programs"]["host"]["action"] == "restored"
                {
                    return None;
                }
                let status = report["restore"][pipeline]["status"].as_str()?;
                (matches!(status, "exact" | "prefix")
                    && report["steps"]["compile"]["status"] == "passed")
                    .then(|| report["steps"]["compile"]["seconds"].as_f64())
                    .flatten()
            })
            .collect(),
    )
}

fn tests_passed(row: Option<&RunResult>) -> Option<bool> {
    let report = row?.report.as_ref()?;
    let smoke = report["steps"]["smoke"]["status"].as_str();
    match (report["tests"].as_str(), smoke) {
        (Some("failed"), _) | (_, Some("failed")) => Some(false),
        (Some("passed"), Some("passed")) => Some(true),
        // 拆分冒烟前的旧报告没有程序清单和独立的 smoke 字段。
        (Some("passed"), None) if report.get("manifest_sha256").is_none() => Some(true),
        _ => None,
    }
}

fn compare_pushes(pushes: &[[Batch; 2]]) -> Vec<Value> {
    PLATFORMS.iter().map(|platform| {
        let mut standard = Vec::new();
        let mut mbx = Vec::new();
        let mut matched = 0;
        let mut paired = 0;
        for [left, right] in pushes {
            if left.trigger != "push" || right.trigger != "push" || left.sha != right.sha {
                continue;
            }
            let left = left.runs.iter().find(|row| row.worker.platform == platform.name);
            let right = right.runs.iter().find(|row| row.worker.platform == platform.name);
            standard.extend(left);
            mbx.extend(right);
            if let (Some(left), Some(right)) = (tests_passed(left), tests_passed(right)) {
                paired += 1;
                matched += usize::from(left == right);
            }
        }
        let standard_seconds = warm_seconds(&standard, "sccache");
        let mbx_seconds = warm_seconds(&mbx, "mbx");
        json!({
            "platform": platform.name,
            "sccache_warm_median_seconds": standard_seconds,
            "mbx_warm_median_seconds": mbx_seconds,
            "mbx_over_sccache": mbx_seconds.zip(standard_seconds).and_then(|(mbx, left)| (left > 0.0).then_some(mbx / left)),
            "sccache_max_cache_bytes": standard.iter().filter_map(|row| row.bytes).max(),
            "mbx_max_cache_bytes": mbx.iter().filter_map(|row| row.bytes).max(),
            "tests_matched": matched,
            "tests_paired": paired,
        })
    }).collect()
}

pub(super) fn compare(root: &Path, last: usize) -> Result {
    if last == 0 {
        return Err("--last 必须至少为 1".into());
    }
    let source = env::var("GITHUB_REPOSITORY")?;
    owner(&source)?;
    let output = capture(command(root, "gh").args([
        "run",
        "list",
        "--repo",
        &source,
        "--branch",
        "main",
        "--event",
        "push",
        "--workflow",
        "cm-build.yml",
        "--limit",
        &last.to_string(),
        "--json",
        "databaseId",
    ]))?;
    let runs: Vec<Value> = serde_json::from_slice(&output.stdout)?;
    let mut pushes = Vec::new();
    for id in runs.iter().filter_map(|run| run["databaseId"].as_u64()) {
        let standard = download(root, &source, id, "cm-cache-standard", RESULTS);
        let mbx = download(root, &source, id, "cm-cache-mbx", RESULTS);
        match (standard, mbx) {
            (Ok(standard), Ok(mbx)) => pushes.push([standard, mbx]),
            (Err(error), _) | (_, Err(error)) => {
                eprintln!("主仓库运行 #{id} 的配对报告不可用：{error}")
            }
        }
    }
    if pushes.is_empty() {
        return Err("没有可对照的 main push 缓存报告".into());
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&compare_pushes(&pushes))?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_mbx_partial_restore_from_miss() {
        assert_eq!(
            mbx_restore_log("2026-12-12T00:00:00Z Restored mbx cache from mbx-v1-main"),
            Some("mbx-v1-main")
        );
        assert_eq!(
            mbx_restore_log("2026-12-12T00:00:00Z No mbx cache found"),
            Some("")
        );
        assert_eq!(mbx_restore_log("action stopped before restore"), None);
    }

    fn fixture(pipeline: &str, trigger: &str, seconds: f64, tests: &str, bytes: u64) -> Batch {
        let mut restore = json!({});
        restore[pipeline] = json!({"status": "prefix"});
        serde_json::from_value(json!({
            "sha": "matched",
            "pipeline": pipeline,
            "trigger": trigger,
            "runs": [{
                "repo": "example/CM-build-linux-x64",
                "platform": "linux-x64",
                "bytes": bytes,
                "report": {
                    "restore": restore,
                    "steps": {"compile": {"status": "passed", "seconds": seconds}},
                    "tests": tests,
                }
            }]
        }))
        .unwrap()
    }

    #[test]
    fn compares_warm_pushes_and_ignores_warmup() {
        let result = compare_pushes(&[
            [
                fixture("sccache", "push", 120.0, "passed", 1200),
                fixture("mbx", "push", 60.0, "passed", 2000),
            ],
            [
                fixture("sccache", "push", 100.0, "passed", 1100),
                fixture("mbx", "push", 50.0, "failed", 2100),
            ],
            [
                fixture("sccache", "warmup", 20.0, "skipped", 5000),
                fixture("mbx", "warmup", 30.0, "skipped", 6000),
            ],
        ]);
        let row = &result[0];
        assert_eq!(row["sccache_warm_median_seconds"], 110.0);
        assert_eq!(row["mbx_warm_median_seconds"], 55.0);
        assert_eq!(row["mbx_over_sccache"], 0.5);
        assert_eq!(row["sccache_max_cache_bytes"], 1200);
        assert_eq!(row["mbx_max_cache_bytes"], 2100);
        assert_eq!(row["tests_matched"], 1);
        assert_eq!(row["tests_paired"], 2);
    }

    #[test]
    fn successful_mbx_job_with_failed_smoke_does_not_match_a_passing_build() {
        let mut standard = fixture("sccache", "push", 120.0, "passed", 1200);
        let mut mbx = fixture("mbx", "push", 60.0, "passed", 2000);
        standard.runs[0].report.as_mut().unwrap()["steps"]["smoke"] = json!({"status":"passed"});
        mbx.runs[0].worker.conclusion = Some("success".into());
        mbx.runs[0].report.as_mut().unwrap()["manifest_sha256"] = json!("a".repeat(64));
        assert_eq!(tests_passed(mbx.runs.first()), None);
        mbx.runs[0].report.as_mut().unwrap()["steps"]["smoke"] = json!({"status":"failed"});
        assert_eq!(tests_passed(mbx.runs.first()), Some(false));
        let row = &compare_pushes(&[[standard, mbx]])[0];
        assert_eq!(row["tests_paired"], 1);
        assert_eq!(row["tests_matched"], 0);
    }

    #[test]
    fn optional_test_binaries_and_required_release_packages_have_different_outcomes() {
        let plan = json!({"schema":2,"purpose":"pr","source":{"sha":"a".repeat(40)},"platform":"linux-x64",
            "worker":{"branch":"ci-test"},"dispatch":{"run_id":1},"suites":["cli"],"stages":["setup","compile","test","smoke","report"]});
        let mut report = json!({"sha":"a".repeat(40),"platform":"linux-x64","worker":plan["worker"],"dispatch":plan["dispatch"],"tests":"passed",
            "manifest_sha256":"b".repeat(64),"programs":{"host":{"fingerprint":"c".repeat(64),"sha256":"d".repeat(64)}},
            "steps":{"setup":{"status":"passed"},"compile":{"status":"passed"},"test":{"status":"passed"},"smoke":{"status":"passed"}},
            "suites":{"cli":{"status":"passed","action":"executed","fingerprint":"e".repeat(64),
                "inputs":{"case":"cli","binaries":{"host":"d".repeat(64)}}}},
            "artifact":{"status":"failure","id":null,"reusable":false}});
        let mut incomplete = report.clone();
        incomplete["suites"] = json!({});
        assert!(!super::test_stages_complete(&plan, &incomplete));
        incomplete = report.clone();
        incomplete["suites"]["cli"]["action"] = json!("reused");
        assert!(!super::test_stages_complete(&plan, &incomplete));
        assert!(super::test_stages_complete(&plan, &report));
        report.as_object_mut().unwrap().remove("artifact");
        assert!(super::test_stages_complete(&plan, &report));
        report["steps"]["smoke"]["status"] = json!("failed");
        assert!(!super::test_stages_complete(&plan, &report));
        assert!(!super::has_package(
            &json!({"total_count":0,"artifacts":[]}),
            "linux-x64",
            5
        ));
        let mut uploaded = json!({"total_count":1,"artifacts":[{"name":"cm-linux-x64","workflow_run":{"id":5},"id":102,"size_in_bytes":512,"expired":false}]});
        assert!(super::has_package(&uploaded, "linux-x64", 5));
        uploaded["artifacts"][0]["expired"] = json!(true);
        assert!(!super::has_package(&uploaded, "linux-x64", 5));
    }

    #[test]
    fn ignores_the_recorded_linux_x64_cold_compile_in_the_warm_median() {
        // Linux x64 作业 48847458401 和 48855240513 的报告节录。
        let mut cold = fixture("sccache", "manual", 2274.67206196, "failed", 5_131_609_494);
        cold.runs[0].report.as_mut().unwrap()["restore"]["sccache"] = json!({
            "status": "miss",
            "key": null
        });
        let mut warm = fixture("sccache", "manual", 308.321901694, "passed", 5_131_313_209);
        warm.runs[0].report.as_mut().unwrap()["restore"]["sccache"] = json!({
            "status": "prefix",
            "key": "cm-g1-sccache-linux-x64-1.95.0-main-48847458401-1"
        });
        let mut reused = fixture("sccache", "push", 1.2, "passed", 1000);
        let report = reused.runs[0].report.as_mut().unwrap();
        report["restore"]["sccache"] = json!({"status":"exact"});
        report["compile_counts"] = json!({"host":0,"mod-test":1});
        assert_eq!(warm_seconds(&[&reused.runs[0]], "sccache"), None);
        assert_eq!(
            warm_seconds(&[&cold.runs[0], &warm.runs[0], &reused.runs[0]], "sccache"),
            Some(308.321901694)
        );
    }
}
