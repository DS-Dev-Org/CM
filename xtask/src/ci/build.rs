// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod artifacts;
mod batches;
mod host_release;
mod matrix;
mod meter;
mod nextest;
mod programs;
mod recipe;
mod timings;
pub(super) use matrix::{verify_matrix, verify_move};
use recipe::Cache;

pub(super) fn preview_host(
    root: &Path,
    upstream: &Path,
    platform: &Platform,
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut report = json!({});
    super::environment::prepare(root, platform, "standard", false, &mut report)?;
    let (_, inputs) = host_release::plan(root, upstream, platform, Cache::None, &mut report)?;
    Ok(inputs)
}

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::plan::{Stage, stages};
use super::{Platform, Result, capture, command, run_command, tools};

const UPSTREAM: &str = "target/upstream/codex/codex-rs";
const OUTPUT: &str = "target/ci-output";
pub(super) const REPORT: &str = "target/cache-report.json";
const TEST_MODS: &str = "target/cm-test-mods";

pub(super) fn workspace_only(plan: &Value) -> bool {
    plan["schema"] == 3
        && plan["role"] == "accept"
        && plan["reuse"] == "auto"
        && plan["carry"].is_null()
        && plan["suites"] == json!([])
        && plan["stages"] == json!(["setup", "compile", "test", "report"])
        && plan["units"].as_object().is_some_and(|units| {
            !units.contains_key("host") && units.keys().any(|k| k.starts_with("test-"))
        })
}

pub(super) fn verify_storage_inputs(root: &Path) -> Result {
    programs::load(root).map(|_| ())
}

pub(super) fn prepare(root: &Path, platform: &Platform) -> Result {
    let version = capture(command(root, "rustc").arg("-vV"))?;
    let version = std::str::from_utf8(&version.stdout)?;
    if !version
        .lines()
        .any(|line| line.strip_prefix("host: ") == Some(platform.host))
    {
        return Err(format!(
            "{} 要求原生工具链 {}\n{version}",
            platform.name, platform.host
        )
        .into());
    }
    crate::upstream::run(root, "sync")?;
    let upstream = root.join(UPSTREAM);
    let toolchain = upstream_toolchain(&upstream)?;
    run_command(command(&upstream, "rustup").args([
        "toolchain",
        "install",
        &toolchain,
        "--profile",
        "minimal",
    ]))?;
    if let Some(target) = platform.target() {
        run_command(command(root, "arch").args(["-x86_64", "/usr/bin/true"]))?;
        run_command(command(&upstream, "rustup").args([
            "target",
            "add",
            "--toolchain",
            &toolchain,
            target,
        ]))?;
    }
    Ok(())
}

fn authorized_stages(
    requested: Option<&str>,
    dispatch: Option<&Value>,
    sha: &str,
    platform: &Platform,
    mode: Cache,
) -> Result<Vec<Stage>> {
    let Some(plan) = dispatch else {
        return stages(requested);
    };
    let allowed = plan["stages"]
        .as_array()
        .ok_or("派发计划缺少阶段")?
        .iter()
        .map(|s| s.as_str().ok_or("非法阶段"))
        .collect::<std::result::Result<Vec<_>, _>>()?
        .join(",");
    let mut selected = stages(Some(requested.unwrap_or(&allowed)))?;
    let permitted = stages(Some(&allowed))?;
    if selected
        .iter()
        .any(|stage| *stage != Stage::Report && !permitted.contains(stage))
    {
        return Err("命令含派发计划没有授权的阶段".into());
    }
    let valid = match plan["schema"].as_u64() {
        Some(1) => {
            if let Some(index) = selected.iter().position(|s| *s == Stage::Test)
                && permitted.contains(&Stage::Package)
                && !permitted.contains(&Stage::Smoke)
            {
                selected.insert(index + 1, Stage::Smoke);
            }
            plan["sha"] == sha
                && plan["pipeline"] == mode.name()
                && plan.get("source").is_none()
                && plan.get("purpose").is_none()
        }
        Some(3) => {
            let route = &plan["role"];
            ((route == "produce"
                && plan["stages"] == json!(["setup", "compile", "report"])
                && plan["suites"] == json!([]))
                || (route == "accept" && plan["origins"].as_array().is_some_and(|o| !o.is_empty())))
                && plan["request"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && plan["generation"].as_u64().is_some_and(|n| n > 0)
                && plan["source"]["sha"] == sha
                && super::plan::candidate::read_only_entry(plan)
                && plan["pipeline"]
                    == if mode == Cache::Mbx {
                        "mbx"
                    } else {
                        "standard"
                    }
        }
        Some(2) => {
            plan["source"]["sha"] == sha
                && super::plan::candidate::read_only_entry(plan)
                && plan["pipeline"]
                    == if mode == Cache::Mbx {
                        "mbx"
                    } else {
                        "standard"
                    }
                && plan.get("sha").is_none()
        }
        _ => false,
    };
    if !valid || plan["platform"] != platform.name {
        return Err("派发计划与当前源码、平台或缓存模式不符".into());
    }
    Ok(selected)
}

// 第一版计划的 test 隐含一次冒烟。分作业时仍按原计划授权，只改变执行位置。
fn linux_stages(
    phase: &str,
    job: Option<&str>,
    requested: Option<&str>,
    dispatch: Option<&Value>,
    sha: &str,
    platform: &Platform,
    mode: Cache,
) -> Result<Vec<Stage>> {
    if phase.is_empty() {
        return authorized_stages(requested, dispatch, sha, platform, mode);
    }
    let Some(plan) = dispatch.filter(|_| platform.image.is_some()) else {
        return Err("Linux 分作业必须有对应的派发计划".into());
    };
    let implicit = phase == "native" && requested == Some("smoke") && plan["schema"] == 1;
    let request = if implicit { Some("test") } else { requested };
    let mut selected = authorized_stages(request, dispatch, sha, platform, mode)?;
    match phase {
        "prepare" => {
            selected.retain(|s| *s != Stage::Smoke);
            if selected.is_empty() || selected.contains(&Stage::Package) {
                return Err("manylinux 只负责准备、编译、测试和报告".into());
            }
        }
        "native" => {
            // 正式标准库同时保留旧入口，只有共享验收模板将原生作业改名。
            let expected = match plan["schema"].as_u64() {
                Some(3) if plan["role"] != "accept" => {
                    return Err("生产作业不能进入原生验收".into());
                }
                Some(3) if plan["worker"]["branch"] == "main" => "verify-native",
                _ => "native-smoke",
            };
            if job != Some(expected) {
                return Err(format!("原生验收必须在 {expected} 作业执行").into());
            }
            if implicit && selected == [Stage::Test, Stage::Smoke] {
                selected.remove(0);
            }
            if !matches!(
                selected.as_slice(),
                [Stage::Smoke | Stage::Package | Stage::Report]
            ) {
                return Err("原生作业只允许独立冒烟、打包或报告".into());
            }
        }
        _ => return Err("未知 Linux 作业阶段".into()),
    }
    Ok(selected)
}

pub(super) fn run(root: &Path, platform: &Platform, args: &[String]) -> Result {
    let mut stage_names = None;
    let mut suites = None;
    let mut cache = None;
    let mut options = args.iter();
    while let Some(flag) = options.next() {
        let value = options.next().ok_or_else(|| format!("{flag} 缺少值"))?;
        match flag.as_str() {
            "--stage" if stage_names.is_none() => stage_names = Some(value.as_str()),
            "--suites" if suites.is_none() => suites = Some(value.as_str()),
            "--cache" if cache.is_none() => {
                cache = Some(match value.as_str() {
                    "none" => Cache::None,
                    "sccache" => Cache::Sccache,
                    "mbx" => Cache::Mbx,
                    _ => return Err(format!("未知 CI 缓存模式 {value}").into()),
                });
            }
            _ => return Err(format!("未知或重复的 CI 参数 {flag}").into()),
        }
    }
    let version = env::var("CM_CI_MBX_VERSION").ok();
    let mode = cache.unwrap_or(if version.is_some() {
        Cache::Mbx
    } else {
        Cache::None
    });
    let phase = env::var("CM_LINUX_PHASE").unwrap_or_default();
    let native = phase == "native";
    if native
        && (platform.image.is_none()
            || env::var_os("AUDITWHEEL_POLICY").is_some()
            || env::consts::OS != "linux"
            || !platform
                .host
                .starts_with(&format!("{}-", env::consts::ARCH)))
    {
        return Err("原生冒烟必须在同一架构的 Ubuntu 作业执行".into());
    }
    if let Some(image) = platform.image
        && !native
        && env::var("AUDITWHEEL_POLICY").as_deref() != Ok("manylinux_2_28")
    {
        let mut native_cpu = json!({});
        super::cpu::current().record(&mut native_cpu);
        println!("CM native before container {native_cpu}");
        let mount = format!("{}:/cm", root.display());
        let uid = local_id(root, "-u")?;
        let gid = local_id(root, "-g")?;
        let mut docker = command(root, "docker");
        docker.args(["run", "--rm"]);
        if let Ok(memory) = env::var("CM_CI_DOCKER_MEMORY") {
            docker.arg(format!("--memory={memory}"));
        }
        docker.args([
            "--volume",
            &mount,
            "--env",
            &format!("CM_CI_UID={uid}"),
            "--env",
            &format!("CM_CI_GID={gid}"),
            "--env",
            "GH_TOKEN",
            "--env",
            "CARGO_HOME=/cm/target/ci-home/cargo",
            "--env",
            "RUSTUP_HOME=/cm/target/ci-home/rustup",
            "--env",
            "CM_PLAN",
            "--env",
            "SCCACHE_CACHE_SIZE",
            "--workdir",
            "/cm",
            image,
            "sh",
            "xtask/src/ci/jobs.sh",
            "--",
            "bash",
            "xtask/src/ci/setup.sh",
            platform.host,
            "cargo",
            "xtask",
            "ci",
            platform.name,
        ]);
        return run_command(docker.args(args));
    }

    let upstream = root.join(UPSTREAM);
    let source = capture(command(root, "git").args(["rev-parse", "HEAD"]))?;
    let sha = std::str::from_utf8(&source.stdout)?.trim();
    let dispatch = env::var("CM_PLAN")
        .ok()
        .map(|raw| serde_json::from_str::<Value>(&raw))
        .transpose()?;
    if let Some(plan) = dispatch.as_ref()
        && let Ok(repository) = env::var("GITHUB_REPOSITORY")
        && repository.contains("/CM-build-")
    {
        let branch = if matches!(plan["schema"].as_u64(), Some(2 | 3))
            && plan["worker"]["branch"] == "ci-test"
        {
            "refs/heads/ci-test"
        } else {
            "refs/heads/main"
        };
        if env::var("GITHUB_REF").as_deref() != Ok(branch) {
            return Err("构建库分支与计划版本不符".into());
        }
    }
    let stages = linux_stages(
        &phase,
        env::var("GITHUB_JOB").ok().as_deref(),
        stage_names,
        dispatch.as_ref(),
        sha,
        platform,
        mode,
    )?;

    if suites.is_some()
        && (dispatch.is_some()
            || !stages.contains(&Stage::Smoke)
            || stages.contains(&Stage::Package))
    {
        return Err("--suites 仅用于本地 smoke 调试，不得覆盖派发或打包".into());
    }

    let mut report = if !stages.contains(&Stage::Setup) && root.join(REPORT).is_file() {
        let report: Value = serde_json::from_slice(&fs::read(root.join(REPORT))?)?;
        if report["sha"] != sha
            || report["platform"] != platform.name
            || report["pipeline"] != mode.name()
            || !report["steps"].is_object()
        {
            return Err("缓存报告无效或与当前构建不符，请先执行 setup".into());
        }
        report
    } else {
        json!({
            "sha": sha,
            "platform": platform.name,
            "pipeline": mode.name(),
            "trigger": dispatch.as_ref().and_then(|p| p["trigger"].as_str().or(p["purpose"].as_str())),
            "line": dispatch.as_ref().and_then(|p| p["line"].as_str()),
            "cache_write": dispatch.as_ref().is_some_and(|p| p["cache"]["write"] == true),
            "storage_policy": dispatch.as_ref().and_then(|p| p.get("storage")).map(|g| &g["policy"]),
            "tests": "skipped",
            "steps": {}
        })
    };
    if native {
        let id = env::var("CM_NATIVE_ARTIFACT")?.parse::<u64>()?;
        if id == 0 || report["steps"]["test"]["status"] != "passed" {
            return Err("原生冒烟缺少本次工作区测试证据".into());
        }
        report["native_smoke"] = json!({"runner":platform.runner,"artifact_id":id});
    }
    let selected = match suites {
        Some("failed") => Some(failed_suites(&report)?),
        other => other.map(str::to_owned),
    };
    let start = std::time::Instant::now();
    let run_stages = (|| -> Result {
        for stage in stages {
            let phase_start = std::time::Instant::now();
            begin_stage(root, &mut report, stage)?;
            let measure = super::metrics::Measure::begin(root);
            if stage == Stage::Compile || (native && stage == Stage::Smoke) {
                let pipeline = if mode == Cache::Mbx {
                    "mbx"
                } else {
                    "standard"
                };
                super::environment::prepare(root, platform, pipeline, native, &mut report)?;
            }
            let result = match stage {
                Stage::Setup => (|| -> Result {
                    if mode == Cache::Sccache {
                        tools::install(root, platform)?;
                    } else {
                        tools::prepare_nextest(root, platform)?;
                    }
                    if env::var("CM_CI_PREPARED").as_deref() != Ok(platform.name) {
                        prepare(root, platform)?;
                    }
                    Ok(())
                })(),
                Stage::Compile => compile(root, &upstream, platform, mode, &mut report),
                Stage::Test | Stage::Smoke | Stage::Package
                    if report["steps"]["compile"]["status"] != "passed" =>
                {
                    Err("需要先成功执行 compile 阶段".into())
                }
                Stage::Test
                    if dispatch
                        .as_ref()
                        .is_some_and(|p| p["role"] == "accept" && p["carry"].is_object()) =>
                {
                    let carry = &dispatch.as_ref().unwrap()["carry"];
                    let source = root
                        .parent()
                        .ok_or("缺少受信任目录")?
                        .join("cm-verified/fixtures");
                    if !source.symlink_metadata()?.is_dir()
                        || carry["report"].as_u64().is_none_or(|n| n == 0)
                    {
                        return Err("缺少 Rust 原始记录或夹具".into());
                    }
                    fs::rename(source, root.join("target/host-fixtures"))?;
                    report["test_source"] = carry.clone();
                    report["tests"] = json!("passed");
                    Ok(())
                }
                Stage::Test => {
                    let result = programs::run(root, platform, &mut report).and_then(|()| {
                        if dispatch.as_ref().is_some_and(|p| {
                            p["inject_failure"] == "test"
                                || (p["schema"] == 2
                                    && p["purpose"] == "manual"
                                    && p["suites"] == json!(["artifact-probe"]))
                        }) {
                            return Err("派发计划要求在 test 阶段注入失败".into());
                        }
                        Ok(())
                    });
                    report["tests"] = json!(if result.is_ok() { "passed" } else { "failed" });
                    result
                }
                Stage::Smoke if report["steps"]["test"]["status"] != "passed" => {
                    Err("需要先成功执行 test 阶段".into())
                }
                Stage::Smoke => smoke(root, &upstream, platform, selected.as_deref(), &mut report),
                Stage::Package
                    if report["steps"]["smoke"]["status"] != "passed"
                        || report["debug_suites"] == true =>
                {
                    Err("打包前必须取得本次 smoke 通过的证据".into())
                }
                Stage::Package => package(root, &upstream, platform),
                Stage::Report if native => {
                    // 编译作业已记录缓存和编译产物。原生作业没有相应的凭据和步骤输出。
                    let plan = dispatch.as_ref().ok_or("缺少派发计划")?;
                    if matches!(plan["schema"].as_u64(), Some(2 | 3)) {
                        report["required_stages_passed"] =
                            json!(super::reports::test_stages_complete(plan, &report));
                    }
                    Ok(())
                }
                Stage::Report => (|| -> Result {
                    if let Some(plan) = dispatch.as_ref()
                        && matches!(plan["schema"].as_u64(), Some(2 | 3))
                    {
                        artifacts::annotate(&mut report, plan)?;
                    }
                    super::cache::record_worker(root, dispatch.as_ref(), &mut report)
                })(),
            };
            report["steps"][stage.name()] = json!({
                "status": if result.is_ok() { "passed" } else { "failed" },
                "seconds": phase_start.elapsed().as_secs_f64(),
                "error": result.as_ref().err().map(ToString::to_string)
            });
            report["measurements"][stage.name()] = measure.finish(stage.name());
            save_report(root, &report)?;
            if stage == Stage::Report {
                let metrics =
                    super::metrics::report(root, "worker", platform.name, &root.join(REPORT))?;
                report["performance"] = serde_json::from_slice(&metrics)?;
                save_report(root, &report)?;
            }
            result?;
        }
        Ok(())
    })();
    run_stages?;
    println!(
        "{} 完成，耗时 {:.1} 秒",
        platform.name,
        start.elapsed().as_secs_f64()
    );
    std::io::stdout().flush()?;
    Ok(())
}

fn begin_stage(root: &Path, report: &mut Value, stage: Stage) -> Result {
    if matches!(stage, Stage::Compile | Stage::Test) {
        report["tests"] = json!("skipped");
        if let Some(fields) = report.as_object_mut() {
            fields.remove("rust_tests");
        }
    }
    if matches!(stage, Stage::Compile | Stage::Test | Stage::Smoke)
        && let Some(fields) = report.as_object_mut()
    {
        fields.remove("suites");
        fields.remove("debug_suites");
    }
    let order = stages(None)?;
    let current = order.iter().position(|s| *s == stage).unwrap();
    if let Some(steps) = report["steps"].as_object_mut() {
        for stale in &order[current + 1..] {
            steps.remove(stale.name());
        }
    }
    if stage == Stage::Compile
        && let Some(report) = report.as_object_mut()
    {
        report.remove("compile_counts");
        report.remove("compiler_runs");
        report.remove("transfers");
        report.remove("programs");
        report.remove("manifest_sha256");
        report.remove("nextest_inputs");
        report.remove("test_misses");
        report.remove("sccache");
        report.remove("mbx");
    }
    report["steps"][stage.name()] = json!({"status": "running"});
    save_report(root, report)
}

pub(super) fn save_report(root: &Path, report: &Value) -> Result {
    let directory = root.join("target");
    fs::create_dir_all(&directory)?;
    let mut file = tempfile::NamedTempFile::new_in(&directory)?;
    serde_json::to_writer_pretty(&mut file, report)?;
    file.persist(root.join(REPORT))?;
    Ok(())
}

fn finish_sccache(root: &Path, platform: &Platform, report: &mut Value) -> Result {
    // 全量恢复不会启动 sccache，也没有本次编译统计。不能把服务器缺失当作测试失败。
    if report["compile_counts"].as_object().is_some_and(|counts| {
        (counts.contains_key("host") || (report["workspace_only"] == true && !counts.is_empty()))
            && counts
                .iter()
                .all(|(key, count)| count == 0 && report["programs"][key]["action"] == "restored")
    }) {
        report["sccache"] = json!({"status":"not_used","reason":"all_programs_restored"});
        return Ok(());
    }
    let executable = tools::sccache(root, platform);
    let mut sccache = command(root, &executable);
    Cache::sccache_env(root, platform, &mut sccache);
    let stats = capture(sccache.args(["--show-stats", "--stats-format", "json"]));
    let mut stop = command(root, &executable);
    Cache::sccache_env(root, platform, &mut stop);
    let stopped = run_command(stop.arg("--stop-server"));
    stats.and_then(|data| {
        report["sccache"] = serde_json::from_slice(&data.stdout)?;
        stopped
    })
}

fn compile(
    root: &Path,
    upstream: &Path,
    platform: &Platform,
    mode: Cache,
    report: &mut Value,
) -> Result {
    let mbx_before = (mode == Cache::Mbx)
        .then(|| super::workers::mbx_compilations(upstream))
        .transpose()?;
    let result = programs::prepare(root, upstream, platform, mode, report);
    let stats = if let Some(before) = mbx_before {
        super::workers::mbx_run_stats(upstream, before).map(|stats| report["mbx"] = stats)
    } else if mode == Cache::Sccache {
        finish_sccache(root, platform, report)
    } else {
        Ok(())
    };
    if let Err(error) = stats {
        if result.is_ok() {
            return Err(error);
        }
        eprintln!("采集编译缓存统计失败：{error}");
    }
    result
}

fn verify_pack_helper(target: &Path, expected: &str) -> Result {
    let helper = target.join(nextest::author_binary());
    if !helper.symlink_metadata()?.is_file()
        || !helper.canonicalize()?.starts_with(target.canonicalize()?)
        || super::fingerprint::hash_file(&helper)? != expected
    {
        return Err("示例打包工具已变化".into());
    }
    Ok(())
}

pub(super) fn pack_examples(root: &Path, helper: Option<&str>, record: &mut Value) -> Result {
    let base = root.join("examples/mods");
    let cargo = env!("CARGO");
    let target = root.join("target");
    if let Some(hash) = helper {
        verify_pack_helper(&target, hash)?;
        record["helper"] = json!({"source":"nextest","sha256":hash});
    } else {
        run_command(
            command(root, cargo)
                .args(["build", "--locked", "-p", "cargo-cm", "--target-dir"])
                .arg(&target),
        )?;
        record["helper"] = json!({"source":"cargo"});
    }
    let path = env::join_paths(
        std::iter::once(target.join("debug"))
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )?;
    let mut passed = true;
    record["pack"] = json!({});
    for item in fs::read_dir(&base)? {
        let dir = item?.path();
        if dir.join("Cargo.toml").is_file() {
            let status = command(&dir, cargo)
                .args(["cm", "pack"])
                .env("PATH", &path)
                .env("CARGO_TARGET_DIR", &target)
                .status()?;
            let name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("非法示例名")?;
            record["pack"][name] = json!(status.code());
            passed &= status.success();
        }
    }
    if !passed || record["pack"] == json!({}) {
        return Err("缺少示例包或打包失败".into());
    }
    Ok(())
}

pub(super) fn quick_mods(root: &Path, platform: &Platform) -> Result {
    compile_mods(root, platform, Cache::None)
}

fn compile_mods(root: &Path, platform: &Platform, mode: Cache) -> Result {
    for fixture in fs::read_dir(root.join("tests/mods"))? {
        let directory = fixture?.path();
        if directory.join("Cargo.toml").is_file() {
            run_command(&mut recipe::test_mod(root, platform, mode, &directory)?)?;
        }
    }
    Ok(())
}

pub(super) fn windows_temp(platform: &Platform) -> Result<Option<tempfile::TempDir>> {
    if !platform.host.contains("windows") {
        return Ok(None);
    }
    let path = env::var_os("RUNNER_TEMP").map_or_else(env::temp_dir, PathBuf::from);
    fs::create_dir_all(&path)?;
    Ok(Some(tempfile::tempdir_in(path)?))
}

fn host_binary(upstream: &Path, platform: &Platform) -> PathBuf {
    upstream
        .join("target")
        .join(platform.target().unwrap_or(platform.host))
        .join("release")
        .join(if platform.host.contains("windows") {
            "cm.exe"
        } else {
            "cm"
        })
}

fn failed_suites(report: &Value) -> Result<String> {
    let failed = report["suites"]
        .as_object()
        .ok_or("本轮还没有 smoke 报告")?
        .iter()
        .filter(|(_, row)| row["status"] == "failed")
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    if failed.is_empty() {
        return Err("没有失败的套件".into());
    }
    Ok(failed.join(","))
}

fn smoke(
    root: &Path,
    upstream: &Path,
    platform: &Platform,
    selected: Option<&str>,
    report: &mut Value,
) -> Result {
    let windows = platform.host.contains("windows");
    let scratch = windows_temp(platform)?;
    let programs = programs::load(root)?;
    let binary = programs["host"].path(root)?;
    if binary != host_binary(upstream, platform) {
        return Err("Host 清单与目标架构不一致".into());
    }
    if platform.image.is_some() {
        verify_glibc(root, &binary)?;
    }

    let mut smoke = command(root, if windows { "python" } else { "python3" });
    if platform.reference.ends_with("-apple-darwin") {
        tools::test_environment(root, platform, &mut smoke)?;
        smoke.env("CM_AUTHOR_BIN", programs["aux-cargo-cm"].verify(root)?);
    }
    smoke
        .args([
            "-I",
            "-B",
            "xtask/src/ci/smoke.py",
            "--target",
            platform.reference,
        ])
        .arg("--fixtures")
        .arg(root.join("target/host-fixtures"))
        .arg(&binary);
    if let Some(scratch) = &scratch {
        smoke.envs([("TEMP", scratch.path()), ("TMP", scratch.path())]);
    }
    if let Some(list) = selected {
        smoke.arg("--suites").arg(list);
    }
    report["debug_suites"] = json!(selected.is_some());
    let path = root.join("target/ci-suites.json");
    if path.try_exists()? {
        fs::remove_file(&path)?;
    }
    let result = run_command(&mut smoke);
    if path.is_file() {
        report["suites"] = serde_json::from_slice(&fs::read(path)?)?;
    }
    result?;
    if !report["suites"]
        .as_object()
        .is_some_and(|rows| !rows.is_empty() && rows.values().all(|r| r["status"] == "passed"))
    {
        return Err("smoke 缺少通过记录".into());
    }
    Ok(())
}

fn package(root: &Path, upstream: &Path, platform: &Platform) -> Result {
    let binary = programs::load(root)?["host"].path(root)?;
    if binary != host_binary(upstream, platform) {
        return Err("打包的 Host 路径不符".into());
    }
    let output = root.join(OUTPUT);
    fs::create_dir_all(&output)?;
    let staging = tempfile::tempdir_in(&output)?;
    fs::copy(&binary, staging.path().join(binary.file_name().unwrap()))?;

    for document in ["LICENSE-APACHE", "LICENSE-MIT", "LICENSE-MPL", "NOTICE"] {
        fs::copy(root.join(document), staging.path().join(document))?;
    }

    let archive = tempfile::NamedTempFile::new_in(&output)?.into_temp_path();
    run_command(
        command(root, "tar")
            .arg("-czf")
            .arg(archive.strip_prefix(root)?)
            .arg("-C")
            .arg(staging.path())
            .arg("."),
    )?;
    archive.persist(output.join(format!("cm-{}.tar.gz", platform.name)))?;

    Ok(())
}

pub(super) fn upstream_toolchain(upstream: &Path) -> Result<String> {
    let file = fs::read_to_string(upstream.join("rust-toolchain.toml"))?;
    let table = toml::from_str::<toml::Table>(&file)?;
    table
        .get("toolchain")
        .and_then(|value| value.get("channel"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or("上游未固定 Rust 工具链".into())
}

fn local_id(root: &Path, flag: &str) -> Result<u32> {
    let output = capture(command(root, "id").arg(flag))?;
    Ok(std::str::from_utf8(&output.stdout)?.trim().parse()?)
}

fn verify_glibc(root: &Path, binary: &Path) -> Result {
    let dynamic = capture(command(root, "objdump").arg("-p").arg(binary))?;
    if !std::str::from_utf8(&dynamic.stdout)?
        .lines()
        .any(|line| line.split_whitespace().eq(["NEEDED", "libc.so.6"]))
    {
        return Err("cm 必须动态链接 glibc".into());
    }

    let symbols = capture(command(root, "objdump").arg("-T").arg(binary))?;
    glibc_symbols(std::str::from_utf8(&symbols.stdout)?)
}

fn glibc_symbols(symbols: &str) -> Result {
    let mut seen = false;
    for field in symbols.split_whitespace() {
        let Some(version) = field.trim_matches(['(', ')']).strip_prefix("GLIBC_") else {
            continue;
        };
        seen = true;
        let parts = version
            .split('.')
            .map(str::parse::<u16>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !(2..=3).contains(&parts.len()) || parts.as_slice() > &[2, 28, 0] {
            return Err(format!("不符合 glibc 2.28 基线的版本 GLIBC_{version}").into());
        }
    }
    if !seen {
        return Err("未找到 glibc 动态符号版本".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Cache, Path, REPORT, Stage, Value, begin_stage, fs, glibc_symbols};
    use crate::ci::PLATFORMS;
    use serde_json::json;

    #[test]
    fn independent_smoke_cases_and_failures() {
        let python = if cfg!(windows) { "python" } else { "python3" };
        let package = std::env::current_dir().unwrap();
        let root = package.parent().unwrap();
        super::run_command(super::command(root, python).args([
            "-I",
            "-B",
            "xtask/src/ci/test_smoke.py",
        ]))
        .unwrap();
        let report = json!({"suites": {
            "translation": {"status": "failed"}, "budget": {"status": "passed"}
        }});
        assert_eq!(super::failed_suites(&report).unwrap(), "translation");
        assert!(super::failed_suites(&json!({})).is_err());
    }

    #[test]
    fn dispatched_stages_respect_test_only_package_and_warmup() {
        use super::authorized_stages;
        let platform = &PLATFORMS[0];
        let sha = "a".repeat(40);
        for stages in [
            "setup,compile,report",
            "setup,compile,test,smoke,report",
            "setup,compile,test,smoke,package,report",
        ] {
            let plan = json!({"schema":2, "source": {"sha":sha}, "platform":platform.name, "pipeline":"standard",
                    "worker":{"branch":"ci-test"}, "cache":{"write":false}, "stages":stages.split(',').collect::<Vec<_>>()});
            let select = |s| authorized_stages(s, Some(&plan), &sha, platform, Cache::Sccache);
            assert_eq!(select(None).unwrap(), super::stages(Some(stages)).unwrap());
            assert_eq!(select(Some("package")).is_ok(), stages.contains("package"));
            assert_eq!(select(Some("smoke")).is_ok(), stages.contains("smoke"));
            for invalid in [
                "smoke,test",
                "compile,setup",
                "smoke,smoke",
                "unknown",
                "test,report,package",
            ] {
                assert!(select(Some(invalid)).is_err());
            }
        }
    }

    #[test]
    fn linux_handoff_preserves_authorized_stages() {
        let linux = &PLATFORMS[0];
        let sha = "a".repeat(40);
        let v1 = json!({"schema":1, "platform":linux.name, "pipeline":"sccache", "sha":sha,
            "stages":["setup","compile","test","package","report"]});
        let v2 = json!({"schema":2, "platform":linux.name, "pipeline":"standard", "source":{"sha":sha},
            "worker":{"branch":"ci-test"}, "cache":{"write":false},
            "stages":["setup","compile","test","smoke","report"]});
        let select = |p, phase, stage| {
            super::linux_stages(
                phase,
                Some("native-smoke"),
                Some(stage),
                Some(p),
                &sha,
                linux,
                Cache::Sccache,
            )
        };
        for p in [&v1, &v2] {
            assert_eq!(select(p, "prepare", "test").unwrap(), [Stage::Test]);
            assert_eq!(select(p, "native", "smoke").unwrap(), [Stage::Smoke]);
            assert!(select(p, "native", "test").is_err());
            assert!(select(p, "prepare", "smoke").is_err());
            assert!(select(p, "prepare", "package").is_err());
        }
        assert_eq!(select(&v1, "native", "package").unwrap(), [Stage::Package]);
        assert!(select(&v2, "native", "package").is_err());
        for mut p in [v1, v2] {
            p["stages"] = json!(["setup", "compile"]);
            assert!(
                super::linux_stages(
                    "native",
                    Some("native-smoke"),
                    Some("smoke"),
                    Some(&p),
                    &sha,
                    linux,
                    Cache::Sccache
                )
                .is_err()
            );
        }
    }

    #[test]
    fn linux_native_job_matches_approved_worker_and_role() {
        let sha = "a".repeat(40);
        for linux in PLATFORMS.iter().filter(|p| p.image.is_some()) {
            let mut plan = json!({
                "schema":3, "role":"accept", "platform":linux.name, "pipeline":"standard",
                "worker":{"branch":"main"}, "cache":{"write":false}, "line":"main",
                "purpose":"push", "reuse":"auto", "request":"b".repeat(64), "generation":1,
                "source":{"sha":sha,"repository":crate::ci::plan::candidate::REPOSITORY},
                "dispatch":{"sha":sha}, "origins":[{"id":1}],
                "stages":["setup","compile","test","smoke","report"]
            });
            let select = |p: &Value, job, stage| {
                super::linux_stages(
                    "native",
                    job,
                    Some(stage),
                    Some(p),
                    &sha,
                    linux,
                    Cache::Sccache,
                )
            };
            for stage in ["smoke", "report"] {
                assert!(select(&plan, Some("verify-native"), stage).is_ok());
                for job in [None, Some("native-smoke"), Some("verify"), Some("delivery")] {
                    assert!(select(&plan, job, stage).is_err());
                }
            }
            assert!(select(&plan, Some("verify-native"), "package").is_err());
            plan["worker"]["branch"] = json!("ci-test");
            assert!(select(&plan, Some("verify-native"), "smoke").is_err());
            plan["purpose"] = json!("manual");
            assert!(select(&plan, Some("native-smoke"), "smoke").is_ok());
            assert!(select(&plan, Some("verify-native"), "smoke").is_err());
            plan["role"] = json!("produce");
            plan["stages"] = json!(["setup", "compile", "report"]);
            plan["suites"] = json!([]);
            assert!(select(&plan, Some("native-smoke"), "report").is_err());
        }
    }

    #[test]
    fn glibc_symbol_limit() {
        assert!(glibc_symbols("DF *UND* (GLIBC_2.28) statx\nDF *UND* (GLIBC_2.2.5) free").is_ok());
        assert!(glibc_symbols("DF *UND* (GLIBC_2.34) pthread_create").is_err());
        assert!(glibc_symbols("DF *UND* (GLIBC_PRIVATE) symbol").is_err());
        assert!(glibc_symbols("no version").is_err());
    }

    #[test]
    fn listed_pack_helper_is_bound_to_the_tested_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(super::nextest::author_binary());
        std::fs::create_dir(temp.path().join("debug")).unwrap();
        std::fs::write(&path, b"tested").unwrap();
        let hash = crate::ci::fingerprint::hash_file(&path).unwrap();
        super::verify_pack_helper(temp.path(), &hash).unwrap();
        std::fs::write(path, b"changed").unwrap();
        assert!(super::verify_pack_helper(temp.path(), &hash).is_err());
    }

    #[test]
    fn early_workspace_cannot_authorize_smoke_or_package() {
        let mut packet = json!({"schema":3, "role":"accept", "reuse":"auto", "carry":null,
            "suites":[], "units":{"test-a":"fp"}, "stages":["setup","compile","test","report"]});
        assert!(super::workspace_only(&packet));
        for (key, value) in [
            ("schema", json!(2)),
            ("reuse", json!("retest")),
            ("role", json!("produce")),
            ("carry", json!({"report":7})),
            ("suites", json!(["cli"])),
            ("units", json!({"host":"fp"})),
            (
                "stages",
                json!(["setup", "compile", "test", "smoke", "report"]),
            ),
            (
                "stages",
                json!(["setup", "compile", "test", "smoke", "package", "report"]),
            ),
        ] {
            let old = std::mem::replace(&mut packet[key], value);
            assert!(!super::workspace_only(&packet), "{key}");
            packet[key] = old;
        }
        let root = tempfile::tempdir().unwrap();
        let mut report = json!({"workspace_only":true,"compile_counts":{"test-a":0},
            "programs":{"test-a":{"action":"restored"}}});
        super::finish_sccache(root.path(), &PLATFORMS[0], &mut report).unwrap();
        assert_eq!(report["sccache"]["status"], "not_used");
    }

    #[test]
    fn complete_restore_needs_no_sccache_server() {
        let root = tempfile::tempdir().unwrap();
        let platform = &PLATFORMS[0];
        let mut report = json!({"compile_counts":{"host":0,"test-xtask":0},
            "programs":{"host":{"action":"restored"},"test-xtask":{"action":"restored"}}});
        super::finish_sccache(root.path(), platform, &mut report).unwrap();
        assert_eq!(report["sccache"]["status"], "not_used");
        report["programs"]["test-xtask"]["action"] = json!("compiled");
        report["compile_counts"]["test-xtask"] = json!(1);
        assert!(super::finish_sccache(root.path(), platform, &mut report).is_err());
        assert!(super::finish_sccache(root.path(), platform, &mut json!({})).is_err());
    }

    #[test]
    fn cache_mode_cargo_environment() {
        let root = Path::new("/cm");
        let platform = &PLATFORMS[0];
        for mode in [Cache::None, Cache::Sccache, Cache::Mbx] {
            let cargo = mode.cargo(root, platform, root);
            let override_value = |name: &str| {
                cargo
                    .get_envs()
                    .find_map(|(key, value)| (key == name).then_some(value).flatten())
            };
            assert_eq!(
                override_value("CARGO_PROFILE_DEV_DEBUG").unwrap(),
                "line-tables-only"
            );
            assert_eq!(
                override_value("CARGO_PROFILE_TEST_DEBUG").unwrap(),
                "line-tables-only"
            );
            assert_eq!(
                override_value("RUSTC_WRAPPER").is_some(),
                mode == Cache::Sccache
            );
            assert_eq!(
                override_value("CARGO_INCREMENTAL").is_some(),
                mode != Cache::Mbx
            );
            if mode == Cache::Sccache {
                assert_eq!(override_value("SCCACHE_IDLE_TIMEOUT").unwrap(), "0");
            }
        }
    }

    #[test]
    fn production_fixtures_keep_the_original_contract_and_one_smoke() {
        use super::authorized_stages;
        use crate::ci::{plan, workers::Kind};
        let repo = crate::ci::plan_fixture();
        let platform = &PLATFORMS[0];
        for (trigger, reference, kind, mode) in [
            ("push", "refs/heads/main", Kind::Standard, Cache::Sccache),
            (
                "push",
                "refs/heads/release/0.175",
                Kind::Standard,
                Cache::Sccache,
            ),
            ("tag", "refs/tags/v1.0.0", Kind::Standard, Cache::Sccache),
            (
                "backfill",
                "refs/tags/v1.0.0",
                Kind::Standard,
                Cache::Sccache,
            ),
            ("warmup", "refs/heads/main", Kind::Standard, Cache::Sccache),
            ("push", "refs/heads/main", Kind::Mbx, Cache::Mbx),
            ("warmup", "refs/heads/main", Kind::Mbx, Cache::Mbx),
        ] {
            let options = plan::Options::parse(&[
                "--trigger".into(),
                trigger.into(),
                "--ref".into(),
                reference.into(),
            ])
            .unwrap();
            let p =
                serde_json::to_value(plan::make(repo.path(), platform, kind, &options).unwrap())
                    .unwrap();
            assert_eq!(p["schema"], 1);
            assert_eq!(p["platform"], platform.name);
            assert_eq!(p["pipeline"], mode.name());
            assert_eq!(
                p["trigger"],
                if trigger == "backfill" {
                    "tag"
                } else {
                    trigger
                }
            );
            assert!(p.get("source").is_none() && p.get("reuse").is_none());
            if matches!(trigger, "tag" | "backfill") {
                assert_eq!(p["cache"]["write"], false);
            }
            let warmup = trigger == "warmup";
            let stages = if warmup {
                json!(["setup", "compile"])
            } else {
                json!(["setup", "compile", "test", "package", "report"])
            };
            assert_eq!(p["stages"], stages);
            let sha = p["sha"].as_str().unwrap();
            let select = |arg: &str| authorized_stages(Some(arg), Some(&p), sha, platform, mode);
            let mut executed = select("setup,compile").unwrap();
            if warmup {
                assert!(select("test").is_err());
                assert!(select("package").is_err());
            } else {
                executed.extend(select("test").unwrap());
                executed.extend(select("package").unwrap());
            }
            executed.extend(select("report").unwrap());
            assert_eq!(
                executed.iter().filter(|s| **s == Stage::Smoke).count(),
                usize::from(!warmup)
            );
            if !warmup {
                assert_eq!(executed, super::stages(None).unwrap());
            }
        }
        let options = plan::Options::parse(&[
            "--trigger".into(),
            "backfill".into(),
            "--ref".into(),
            "refs/tags/v2.0.0".into(),
        ])
        .unwrap();
        assert!(plan::make(repo.path(), platform, Kind::Standard, &options).is_err());
    }

    #[test]
    fn interrupted_compile_cannot_reuse_a_previous_pass() {
        let root = tempfile::tempdir().unwrap();
        let mut report = json!({
            "tests": "passed",
            "sccache": {"hit": 1},
            "steps": {
                "compile": {"status": "passed"},
                "test": {"status": "passed"},
                "smoke": {"status": "passed"},
                "package": {"status": "passed"}
            }
        });
        begin_stage(root.path(), &mut report, Stage::Compile).unwrap();
        let bytes = fs::read(root.path().join(REPORT)).unwrap();
        let report: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(report["steps"]["compile"]["status"], "running");
        assert_eq!(report["tests"], "skipped");
        assert!(report["steps"]["test"].is_null());
        assert!(report["steps"]["smoke"].is_null());
        assert!(report["steps"]["package"].is_null());
        assert!(report["sccache"].is_null());
    }
}
