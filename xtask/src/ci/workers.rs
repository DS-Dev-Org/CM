// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{PLATFORMS, Platform, Result, capture, command, plan, run_command};

const WORKFLOW: &str = "build.yml";
const STATE: &str = "target/ci-dispatched.json";
const METRICS: &str = "cm-mbx-metrics";

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Standard,
    Mbx,
}

impl std::str::FromStr for Kind {
    type Err = Box<dyn std::error::Error>;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "standard" | "sccache" => Ok(Self::Standard),
            "mbx" => Ok(Self::Mbx),
            _ => Err(format!("未知构建类型 {value}").into()),
        }
    }
}

pub(super) fn owner(source: &str) -> Result<&str> {
    let (owner, repository) = source.split_once('/').ok_or("主仓库应为 <组织>/<仓库>")?;
    if [owner, repository].into_iter().any(|part| {
        part.is_empty()
            || !part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
    }) || [".", ".."].contains(&repository)
    {
        return Err("无效的 GitHub 仓库名".into());
    }
    Ok(owner)
}

impl Kind {
    pub(super) fn worker(self, owner: &str, platform: &Platform) -> String {
        let suffix = if self == Self::Mbx { "-mbx" } else { "" };
        format!("{owner}/CM-build-{}{suffix}", platform.name)
    }
}

pub(super) fn render(source: &str, platform: &Platform, kind: Kind) -> Result<String> {
    owner(source)?;
    let (name, build) = match kind {
        Kind::Standard => ("sccache", include_str!("standard.yml")),
        Kind::Mbx => ("mbx", include_str!("mbx.yml")),
    };
    let container = platform
        .image
        .map_or_else(String::new, |image| format!("    container: {image}\n"));
    let (prune, tolerate_test, report_env, artifact) = if kind == Kind::Standard {
        (
            concat!(
                "      - name: 修剪旧快照\n",
                "        if: ${{ !cancelled() && steps.save-sccache.outcome == 'success' }}\n",
                "        continue-on-error: true\n",
                "        env:\n",
                "          GH_TOKEN: ${{ github.token }}\n",
                "        run: cargo xtask ci cache prune --this-run\n",
            ),
            "",
            concat!(
                "          CM_SCCACHE_MATCHED: ${{ steps.restore-sccache.outputs.cache-matched-key }}\n",
                "          CM_SCCACHE_SAVE: ${{ steps.save-sccache.outcome }}\n",
            ),
            format!(
                concat!(
                    "      - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2\n",
                    "        if: ${{{{ !cancelled() && steps.package.outcome == 'success' }}}}\n",
                    "        with:\n",
                    "          name: cm-{}\n",
                    "          path: cm/target/ci-output/*.tar.gz\n",
                    "          if-no-files-found: error\n",
                    "          retention-days: 14\n",
                ),
                platform.name,
            ),
        )
    } else {
        ("", "        continue-on-error: true\n", "", String::new())
    };
    Ok(include_str!("worker.yml")
        .replace("@BUILD@", build)
        .replace("@PRUNE@", prune)
        .replace("@TOLERATE_TEST@", tolerate_test)
        .replace("@REPORT_ENV@", report_env)
        .replace("@ARTIFACT@\n", &artifact)
        .replace("@CONTAINER@", &container)
        .replace(
            "@CONTAINER_SETUP@",
            if platform.image.is_some() {
                "      - name: 准备容器中的缓存压缩工具\n        run: rpm -q zstd || dnf install -y zstd\n"
            } else {
                ""
            },
        )
        .replace("@KIND@", name)
        .replace("@SOURCE@", source)
        .replace("@RUNNER@", platform.runner)
        .replace("@PLATFORM@", platform.name)
        .replace("@HOST@", platform.host))
}

fn worker_ref() -> Result<String> {
    let reference = env::var("CM_CI_WORKER_REF").unwrap_or_else(|_| "main".to_owned());
    if reference.is_empty()
        || !reference
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_./".contains(&byte))
    {
        return Err("构建库工作流分支名无效".into());
    }
    Ok(reference)
}

fn check_shell(
    root: &Path,
    source: &str,
    platform: &Platform,
    kind: Kind,
    reference: &str,
) -> Result {
    let repo = kind.worker(owner(source)?, platform);
    let path = format!("repos/{repo}/contents/.github/workflows/{WORKFLOW}?ref={reference}");
    let response = capture(command(root, "gh").args([
        "api",
        "-H",
        "Accept: application/vnd.github.raw+json",
        &path,
    ]))?;
    if response.stdout != render(source, platform, kind)?.as_bytes() {
        return Err(format!("{repo} 的 {WORKFLOW} 与 xtask 模板不一致").into());
    }
    Ok(())
}

pub(super) fn check_shells(root: &Path, source: &str) -> Result {
    let reference = worker_ref()?;
    let mut errors = Vec::new();
    for kind in [Kind::Standard, Kind::Mbx] {
        for platform in PLATFORMS {
            if let Err(error) = check_shell(root, source, platform, kind, &reference) {
                errors.push(format!(
                    "{}：{error}",
                    kind.worker(owner(source)?, platform)
                ));
            }
        }
    }
    if errors.is_empty() {
        return Ok(());
    }
    Err(errors.join("\n").into())
}

pub(super) fn worker_names(kind: Kind) -> Result {
    let names: Vec<_> = PLATFORMS
        .iter()
        .map(|platform| kind.worker("", platform))
        .collect();
    println!(
        "{}",
        names
            .iter()
            .map(|name| name.trim_start_matches('/'))
            .collect::<Vec<_>>()
            .join(",")
    );
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct WorkerRun {
    repo: String,
    platform: String,
    id: Option<u64>,
    conclusion: Option<String>,
    worker_sha: Option<String>,
    seconds: Option<i64>,
}

#[derive(Deserialize, Serialize)]
struct Dispatch {
    sha: String,
    version: Option<String>,
    runs: Vec<WorkerRun>,
}

pub(super) fn api(root: &Path, endpoint: &str) -> Result<Value> {
    let response = capture(command(root, "gh").args(["api", endpoint]))?;
    Ok(serde_json::from_slice(&response.stdout)?)
}

fn trigger(root: &Path, repo: &str, reference: &str, plan: &Value) -> Result<u64> {
    let endpoint = format!("repos/{repo}/actions/workflows/{WORKFLOW}/dispatches");
    let mut child = command(root, "gh")
        .args(["api", "--method", "POST", &endpoint, "--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let body = dispatch_body(reference, plan)?;
    serde_json::to_writer(
        child.stdin.take().ok_or("GitHub API 标准输入不可用")?,
        &body,
    )?;
    let response = child.wait_with_output()?;
    if !response.status.success() {
        return Err(String::from_utf8_lossy(&response.stderr)
            .trim()
            .to_owned()
            .into());
    }
    let reply: Value = serde_json::from_slice(&response.stdout)?;
    reply["workflow_run_id"]
        .as_u64()
        .ok_or("派发接口未返回运行 ID".into())
}

fn dispatch_body(reference: &str, plan: &Value) -> Result<Value> {
    Ok(json!({
        "ref": reference,
        "return_run_details": true,
        "inputs": {"plan": serde_json::to_string(plan)?},
    }))
}

pub(super) fn dispatch(
    root: &Path,
    kind: Kind,
    platform: Option<&Platform>,
    args: &[String],
) -> Result {
    let source = env::var("GITHUB_REPOSITORY")?;
    let org = owner(&source)?;
    let reference = worker_ref()?;
    let options = if platform.is_some() {
        plan::Options::parse(args)?
    } else {
        plan::Options::for_workflow()?
    };
    let plans = platform
        .map_or(PLATFORMS, std::slice::from_ref)
        .iter()
        .map(|platform| {
            Ok((
                platform,
                serde_json::to_value(plan::make(root, platform, kind, &options)?)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let first = &plans[0].1;
    let mut dispatch = Dispatch {
        sha: first["sha"].as_str().ok_or("计划缺少 SHA")?.to_owned(),
        version: first["mbx"]["version"].as_str().map(str::to_owned),
        runs: Vec::new(),
    };
    fs::create_dir_all(root.join("target"))?;
    for (platform, plan) in plans {
        let repo = kind.worker(org, platform);
        let mut run = WorkerRun {
            repo,
            platform: platform.name.to_owned(),
            id: None,
            conclusion: None,
            worker_sha: None,
            seconds: None,
        };
        match check_shell(root, &source, platform, kind, &reference)
            .and_then(|()| trigger(root, &run.repo, &reference, &plan))
        {
            Ok(id) => {
                println!(
                    "{}: https://github.com/{}/actions/runs/{id}",
                    run.platform, run.repo
                );
                run.id = Some(id);
            }
            Err(error) => {
                eprintln!("{}：{error}", run.repo);
                run.conclusion = Some("派发失败".to_owned());
            }
        }
        dispatch.runs.push(run);
        save_state(root, &dispatch)?;
    }
    if platform.is_some() && dispatch.runs[0].id.is_none() {
        return Err("构建库派发失败".into());
    }
    Ok(())
}

pub(super) fn release_version(version: &str) -> bool {
    let mut parts = version.split('.');
    (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            part.parse::<u32>().is_ok() && part.bytes().all(|c| c.is_ascii_digit())
        })
    }) && parts.next().is_none()
}

fn save_state(root: &Path, state: &Dispatch) -> Result {
    let mut file = tempfile::NamedTempFile::new_in(root.join("target"))?;
    serde_json::to_writer(&mut file, state)?;
    file.persist(root.join(STATE))?;
    Ok(())
}

pub(super) fn wait(root: &Path) -> Result {
    let mut state: Dispatch = serde_json::from_slice(&fs::read(root.join(STATE))?)?;
    let start = Instant::now();
    loop {
        for run in state.runs.iter_mut().filter(|run| run.conclusion.is_none()) {
            let id = run.id.ok_or("等待记录缺少运行 ID")?;
            let response = match api(root, &format!("repos/{}/actions/runs/{id}", run.repo)) {
                Ok(data) => data,
                Err(error) => {
                    eprintln!("{} #{id}：{error}", run.repo);
                    continue;
                }
            };
            if response["status"] == "completed" {
                run.conclusion = Some(
                    response["conclusion"]
                        .as_str()
                        .unwrap_or("unknown")
                        .to_owned(),
                );
                run.worker_sha = response["head_sha"].as_str().map(str::to_owned);
                let times = capture(command(root, "gh").args([
                    "run",
                    "view",
                    &id.to_string(),
                    "--repo",
                    &run.repo,
                    "--json",
                    "startedAt,updatedAt",
                    "--jq",
                    "(.updatedAt | fromdateiso8601) - (.startedAt | fromdateiso8601)",
                ]));
                run.seconds = times
                    .ok()
                    .and_then(|output| String::from_utf8_lossy(&output.stdout).trim().parse().ok());
            }
        }
        save_state(root, &state)?;
        let pending = state.runs.iter().any(|run| run.conclusion.is_none());
        if !pending || start.elapsed() >= Duration::from_secs(50 * 60) {
            let mut output = OpenOptions::new()
                .append(true)
                .open(env::var("GITHUB_OUTPUT")?)?;
            writeln!(output, "pending={pending}")?;
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(25));
    }
}

#[derive(Serialize, Deserialize)]
struct MbxStats {
    version: String,
    seconds: f64,
    hits: u64,
    misses: u64,
    bypasses: u64,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct MbxCompilations {
    hits: u64,
    misses: u64,
    bypasses: u64,
    unconsulted: u64,
}

impl MbxCompilations {
    fn delta(self, before: Self) -> Result<Self> {
        let difference =
            |after: u64, before| after.checked_sub(before).ok_or("mbx 编译累计计数减少");
        Ok(Self {
            hits: difference(self.hits, before.hits)?,
            misses: difference(self.misses, before.misses)?,
            bypasses: difference(self.bypasses, before.bypasses)?,
            unconsulted: difference(self.unconsulted, before.unconsulted)?,
        })
    }
}

pub(super) fn mbx_compilations(upstream: &Path) -> Result<MbxCompilations> {
    let report = capture(command(upstream, "mbx").args(["stats", "--json"]))?;
    let stats: Value = serde_json::from_slice(&report.stdout)?;
    let Some(compilations) = stats
        .pointer("/savings/compilations")
        .filter(|value| !value.is_null())
    else {
        return Ok(MbxCompilations::default());
    };
    Ok(MbxCompilations::deserialize(compilations)?)
}

pub(super) fn mbx_run_stats(upstream: &Path, before: MbxCompilations) -> Result<Value> {
    let compilations = mbx_compilations(upstream)?.delta(before)?;
    let version = capture(command(upstream, "mbx").arg("--version"))?;
    let version = std::str::from_utf8(&version.stdout)?
        .trim()
        .strip_prefix("mbx ")
        .filter(|version| release_version(version))
        .ok_or("无法读取 mbx 正式版本")?;
    let action_bool = |name| -> Result<Option<bool>> {
        env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .map(|value| value.parse().map_err(Into::into))
            .transpose()
    };
    Ok(json!({
        "version": version,
        "cache_hit": action_bool("CM_MBX_CACHE_HIT")?,
        "cache_save_eligible": action_bool("CM_MBX_CACHE_SAVE_ELIGIBLE")?,
        "cache_save_reason": env::var("CM_MBX_CACHE_SAVE_REASON").ok(),
        "cache_key": env::var("CM_MBX_CACHE_KEY").ok(),
        "action_version": env::var("CM_CI_MBX_VERSION").ok(),
        "compilations": compilations,
    }))
}

pub(super) fn write_mbx_stats(
    root: &Path,
    upstream: &Path,
    version: &str,
    duration: Duration,
) -> Result {
    let compile = mbx_compilations(upstream)?;
    let metrics = MbxStats {
        version: version.to_owned(),
        seconds: duration.as_secs_f64(),
        hits: compile.hits,
        misses: compile.misses,
        bypasses: compile.bypasses,
    };
    fs::write(
        root.join("target/ci-metrics.json"),
        serde_json::to_vec_pretty(&metrics)?,
    )?;
    Ok(())
}

fn download_metrics(root: &Path, repo: &str, id: u64) -> Result<MbxStats> {
    let dir = tempfile::tempdir()?;
    run_command(
        command(root, "gh")
            .args([
                "run",
                "download",
                &id.to_string(),
                "--repo",
                repo,
                "--name",
                METRICS,
                "--dir",
            ])
            .arg(dir.path()),
    )?;
    Ok(serde_json::from_slice(&fs::read(
        dir.path().join("ci-metrics.json"),
    )?)?)
}

pub(super) fn report(root: &Path) -> Result {
    let state: Dispatch = serde_json::from_slice(&fs::read(root.join(STATE))?)?;
    let mut summary = OpenOptions::new()
        .append(true)
        .open(env::var("GITHUB_STEP_SUMMARY")?)?;
    writeln!(summary, "CM 源码 `{}`\n", state.sha)?;
    if let Some(version) = &state.version {
        writeln!(summary, "mbx `{version}`\n")?;
    }
    writeln!(
        summary,
        "| 平台 | 运行 | Worker SHA | 结果 | 运行秒数 | 缓存字节 | 命中 | 未命中 | 绕过 |"
    )?;
    writeln!(
        summary,
        "| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: |"
    )?;
    let mut passed = true;
    for run in state.runs {
        let status = run.conclusion.as_deref().unwrap_or("等待超时");
        passed &= status == "success";
        let link = run.id.map_or_else(
            || "–".to_owned(),
            |id| format!("[{id}](https://github.com/{}/actions/runs/{id})", run.repo),
        );
        let missing = "–".to_owned();
        let format =
            |number: Option<u64>| number.map_or_else(|| missing.clone(), |n| n.to_string());
        let mut hits = None;
        let mut misses = None;
        let mut bypasses = None;
        let mut bytes = None;
        if let Some(id) = run.id
            && (status == "success" || state.version.is_some() && run.conclusion.is_some())
        {
            match api(root, &format!("repos/{}/actions/cache/usage", run.repo)) {
                Ok(data) => bytes = data["active_caches_size_in_bytes"].as_u64(),
                Err(error) => eprintln!("{} 缓存：{error}", run.repo),
            }
            if let Some(version) = &state.version {
                match download_metrics(root, &run.repo, id) {
                    Ok(metrics) if &metrics.version == version => {
                        hits = Some(metrics.hits);
                        misses = Some(metrics.misses);
                        bypasses = Some(metrics.bypasses);
                    }
                    Ok(metrics) => {
                        eprintln!(
                            "{} mbx 版本为 {}，预期 {version}",
                            run.repo, metrics.version
                        );
                        passed = false;
                    }
                    Err(error) => {
                        eprintln!("{} mbx：{error}", run.repo);
                        passed = false;
                    }
                }
                if bytes.is_none() || run.seconds.is_none() {
                    eprintln!("{} 缺少 mbx 缓存大小或运行耗时", run.repo);
                    passed = false;
                }
            } else {
                let artifacts = api(
                    root,
                    &format!(
                        "repos/{}/actions/runs/{id}/artifacts?name=cm-{}",
                        run.repo, run.platform
                    ),
                );
                if !artifacts.is_ok_and(|data| data["total_count"] == 1) {
                    eprintln!("{} 缺少对应的 CM 产物", run.repo);
                    passed = false;
                }
            }
        }
        writeln!(
            summary,
            "| {} | {link} | `{}` | {status} | {} | {} | {} | {} | {} |",
            run.platform,
            run.worker_sha.as_deref().unwrap_or("–"),
            run.seconds
                .map_or_else(|| missing.clone(), |n| n.to_string()),
            format(bytes),
            format(hits),
            format(misses),
            format(bypasses),
        )?;
    }
    if !passed {
        return Err("部分构建库未完成或验证失败".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_uses_one_plan_and_uploads_the_report_after_failure() {
        let mbx = render("example/CM", &PLATFORMS[0], Kind::Mbx).unwrap();
        let standard = render("example/CM", &PLATFORMS[0], Kind::Standard).unwrap();
        for template in [&mbx, &standard] {
            assert!(template.contains("      plan: {required: true, type: string}"));
            assert!(template.contains("actions: write"));
            assert!(template.contains("!cancelled() && steps.checkout.outcome == 'success'"));
            assert!(template.contains("name: cache-report"));
            assert!(!template.contains("hashFiles("));
            assert!(!template.contains("inputs.source_sha"));
        }
        assert!(standard.contains("cargo xtask ci cache prune --this-run"));
        assert!(standard.contains("steps.package.outcome == 'success'"));
        assert!(mbx.contains(
            "        continue-on-error: true\n        run: cargo xtask ci linux-x64 --stage test"
        ));
        for output in [
            "cache-hit",
            "cache-save-eligible",
            "cache-save-reason",
            "mbx-version",
        ] {
            assert!(mbx.contains(&format!("${{{{ steps.mbx.outputs.{output} }}}}")));
        }
    }

    #[test]
    fn dispatch_sends_only_the_plan() {
        let plan = json!({"sha": "test", "cache": {"write": false}});
        let body = dispatch_body("validation/m0-05", &plan).unwrap();
        assert_eq!(body["ref"], "validation/m0-05");
        assert_eq!(body["inputs"], json!({"plan": plan.to_string()}));
    }

    #[test]
    fn mbx_report_counts_only_this_compile() {
        let before = MbxCompilations {
            hits: 12,
            misses: 1,
            bypasses: 3,
            unconsulted: 5,
        };
        let after = MbxCompilations {
            hits: 15,
            misses: 3,
            bypasses: 6,
            unconsulted: 9,
        };
        let delta = serde_json::to_value(after.delta(before).unwrap()).unwrap();
        assert_eq!(
            delta,
            json!({"hits": 3, "misses": 2, "bypasses": 3, "unconsulted": 4})
        );
        assert!(
            MbxCompilations::default()
                .delta(MbxCompilations {
                    unconsulted: 1,
                    ..Default::default()
                })
                .is_err()
        );
    }
}
