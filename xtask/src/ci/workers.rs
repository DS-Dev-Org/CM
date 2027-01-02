// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod linux;
pub(super) mod manage;
pub(super) mod mapping;
mod push;

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{PLATFORMS, Platform, Result, capture, command, plan};

const WORKFLOW: &str = "build.yml";
// 组织派发 App 的公开机器人账号 ID。工作流不接受个人账号直接提交的计划。
pub(super) const DISPATCH_ACTOR: u64 = 367684286;
const STATE: &str = "target/ci-dispatched.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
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

// macOS 冷编译再运行原生或 Rosetta 冒烟可能超过 100 分钟。
fn build_timeout(platform: &Platform) -> &'static str {
    if platform.name.starts_with("macos-") {
        "180"
    } else {
        "100"
    }
}

pub(super) fn render(source: &str, platform: &Platform, kind: Kind) -> Result<String> {
    owner(source)?;
    let (name, build) = match kind {
        Kind::Standard => ("sccache", include_str!("standard.yml")),
        Kind::Mbx => ("mbx", concat!(include_str!("mbx.yml"), "@ADMISSION@\n")),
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
    let legacy = linux::jobs(include_str!("worker.yml"), platform, false)
        .replace("@PROBE_JOBS@", &bootstrap())
        .replace("@TIMEOUT_MINUTES@", build_timeout(platform))
        .replace("@BUILD@", build)
        .replace("@ADMISSION@", include_str!("storage-admit.yml").trim_end())
        .replace("@MATCHED@", if kind == Kind::Mbx { "" } else {
            "          CM_SCCACHE_MATCHED: ${{ steps.restore-sccache.outputs.cache-matched-key }}"
        })
        .replace("@CACHE@", name)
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
        .replace("@HOST@", platform.host);
    if source != plan::candidate::REPOSITORY {
        return Ok(legacy);
    }
    let shared = render_split(source, platform, kind, true)?;
    let (_, jobs) = shared.split_once("\njobs:\n").ok_or("缺少共享任务")?;
    let jobs = jobs
        .replacen("  verify:\n",concat!("  verify:\n",
            "    if: fromJSON(inputs.plan).schema == 3 && fromJSON(inputs.plan).stages[0] != 'package'\n",
            "    permissions:\n      contents: read\n      actions: read\n"),1)
        .replace("  native-smoke:\n","  verify-native:\n");
    let mut lines = legacy.lines();
    let name = lines.next().ok_or("缺少工作流名称")?;
    let title = lines.next().ok_or("缺少工作流标题")?;
    if !title.starts_with("run-name: CM ") {
        return Err("无法识别正式任务标题".into());
    }
    let header = include_str!("delivery-title.yml")
        .trim_end()
        .replace("@PLATFORM@", platform.name);
    Ok(format!(
        "{name}\n{header}\n{}\n{jobs}",
        lines.collect::<Vec<_>>().join("\n")
    ))
}

pub(super) fn render_test(source: &str, platform: &Platform, kind: Kind) -> Result<String> {
    render_split(source, platform, kind, false)
}

fn bootstrap() -> String {
    // 在固定入口内决定引导额度。旧候选不需要提供脚本，也不执行候选的缓存前置命令。
    include_str!("jobs.sh")
        .lines()
        .map(|s| format!("          {s}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_split(source: &str, platform: &Platform, kind: Kind, production: bool) -> Result<String> {
    if source != plan::candidate::REPOSITORY {
        return Err("测试入口只能绑定 CM 主仓库".into());
    }
    let policy = json!({
        "source": source,
        "repository": kind.worker(owner(source)?, platform),
        "platform": platform.name,
        "pipeline": kind,
        "environment": platform.test_environment(),
        "full": super::route::FULL,
        "generation": super::CACHE_GENERATION,
        "paths": platform.dependency_paths(),
        "sccache_version": (kind == Kind::Standard).then_some(super::SCCACHE_VERSION),
        "dir": format!("cm/{}", super::SCCACHE_DIR),
        "size": platform.sccache_size,
    });
    let check = include_str!("verify_plan.py")
        .replace("@BRANCH@", if production { "main" } else { "ci-test" })
        .replace(
            "@PURPOSE@",
            if production {
                r#"split and purpose == "push" and mode == "auto" and src["sha"] == ctl["sha"]"#
            } else {
                r#"purpose in ("pr", "manual", "compare", "mbx-upgrade", "protocol")"#
            },
        )
        .replace("# @CONTRACT@", include_str!("contract.py"))
        .replace("# @RESTORE@", include_str!("restore.py"))
        .replace("@APP_ID@", &DISPATCH_ACTOR.to_string())
        .replace("@POLICY@", &policy.to_string())
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("          {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let groups = [
        "host",
        "mod-example-tool",
        "rust-author",
        "rust-ext",
        "rust-state",
        "rust-runtime",
        "rust-sdk",
        "rust-tools",
        "rust-core",
    ];
    let uploads = groups
        .iter()
        .map(|name| {
            include_str!("group-upload.yml")
                .trim_end()
                .replace("@GROUP@", name)
                .replace("@DAYS@", if *name == "host" { "30" } else { "14" })
        })
        .collect::<Vec<_>>()
        .join("\n");
    let split = include_str!("bundles.py")
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("          {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (before, rest) = include_str!("test-worker.yml")
        .split_once("@STANDARD@\n")
        .unwrap();
    let (standard, rest) = rest.split_once("@MBX@\n").unwrap();
    let (mbx, after) = rest.split_once("@END@\n").unwrap();
    let (name, cache, build) = match kind {
        Kind::Standard => ("standard", "sccache", standard),
        Kind::Mbx => ("mbx", "mbx", mbx),
    };
    let (container, python, setup) = if let Some(image) = platform.image {
        (
            format!("    container: {image}\n"),
            "/opt/python/cp312-cp312/bin/python3",
            concat!(
                "      - name: 准备容器中的缓存压缩工具\n",
                "        if: steps.checkout.outcome == 'success'\n",
                "        run: rpm -q zstd || dnf install -y zstd\n"
            ),
        )
    } else {
        (
            String::new(),
            if platform.host.contains("windows") {
                "python"
            } else {
                "python3"
            },
            "",
        )
    };
    let delivery = if production {
        use sha2::{Digest, Sha256};
        let mut fixed = policy.clone();
        fixed["recipe"] = json!(format!(
            "{:x}",
            Sha256::digest(include_bytes!("delivery.py"))
        ));
        let (prelude, _) = check
            .split_once("          if __name__ == \"__main__\":")
            .ok_or("校验入口缺失")?;
        let helper = include_str!("delivery.py")
            .lines()
            .map(|line| {
                if line.is_empty() {
                    String::new()
                } else {
                    format!("          {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        include_str!("delivery.yml")
            .replace(
                "@OFFICIAL_PACKAGE@",
                if kind == Kind::Standard {
                    include_str!("official-package.yml").trim_end()
                } else {
                    ""
                },
            )
            .replace("@GUARD@", prelude.trim_end())
            .replace("@DELIVERY@", &helper)
            .replace("@APP_ID@", &DISPATCH_ACTOR.to_string())
            .replace("@POLICY@", &fixed.to_string())
            .replace(
                "@PYTHON@",
                if platform.host.contains("windows") {
                    "python"
                } else {
                    "python3"
                },
            )
    } else {
        String::new()
    };
    Ok(
        (linux::jobs(&format!("{before}{build}{after}"), platform, true) + &delivery)
            .replace("@PROBE_JOBS@", &bootstrap())
            .replace("@TIMEOUT_MINUTES@", build_timeout(platform))
            .replace("@GATE@", &check)
            .replace("@SPLIT_SCRIPT@", &split)
            .replace("@GROUP_UPLOADS@", &uploads)
            .replace("@COMPILER@",if kind==Kind::Mbx {"mbx"}else{"restore-sccache"})
            .replace("@MATCHED@",if kind==Kind::Mbx {""}else{"          CM_SCCACHE_MATCHED: ${{ steps.restore-sccache.outputs.cache-matched-key }}"})
            .replace("@PYTHON@", python)
            .replace("@CONTAINER@", &container)
            .replace("@CONTAINER_SETUP@", setup)
            .replace("@KIND@", name)
            .replace("@CACHE@", cache)
            .replace("@SOURCE@", source)
            .replace("@RUNNER@", platform.runner)
            .replace("@PLATFORM@", platform.name)
            .replace("@HOST@", platform.host),
    )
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
pub(super) struct WorkerRun {
    pub(super) repo: String,
    pub(super) platform: String,
    pub(super) id: Option<u64>,
    pub(super) conclusion: Option<String>,
    pub(super) worker_sha: Option<String>,
    pub(super) seconds: Option<i64>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Dispatch {
    pub(super) sha: String,
    pub(super) version: Option<String>,
    pub(super) pipeline: String,
    pub(super) trigger: String,
    pub(super) reference: String,
    pub(super) runs: Vec<WorkerRun>,
}

fn read_json(
    mut read: impl FnMut() -> Result<Vec<u8>>,
    mut pause: impl FnMut(Duration),
) -> Result<Value> {
    let mut delays = [2, 5, 10, 20].into_iter();
    loop {
        match read() {
            Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
            Err(error) => {
                let detail = error.to_string();
                let transient = [408, 429, 500, 502, 503, 504].iter().any(|status| {
                    detail == format!("gh: HTTP {status}")
                        || detail.ends_with(&format!(" (HTTP {status})"))
                });
                let Some(delay) = delays.next().filter(|_| transient) else {
                    return Err(error);
                };
                eprintln!("GitHub GET 暂时不可用，{delay} 秒后重新读取同一资源");
                pause(Duration::from_secs(delay));
            }
        }
    }
}

pub(super) fn api(root: &Path, endpoint: &str) -> Result<Value> {
    read_json(
        || Ok(capture(command(root, "gh").args(["api", endpoint]))?.stdout),
        std::thread::sleep,
    )
}

pub(super) fn trigger(root: &Path, repo: &str, reference: &str, plan: &Value) -> Result<u64> {
    let endpoint = format!("repos/{repo}/actions/workflows/{WORKFLOW}/dispatches");
    let body = dispatch_body(reference, plan)?;
    let mut child = command(root, "gh")
        .args(["api", "--method", "POST", &endpoint, "--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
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
    match (reference, plan["schema"].as_u64()) {
        ("main", Some(1))
            if plan.get("purpose").is_none()
                && plan.get("source").is_none()
                && plan.get("reuse").is_none()
                && plan.get("worker").is_none()
                && plan["sha"].as_str().is_some_and(plan::candidate::is_sha)
                && matches!(
                    plan["trigger"].as_str(),
                    Some("push" | "tag" | "warmup" | "mbx-upgrade")
                ) => {}
        (plan::candidate::BRANCH, Some(2))
            if plan["worker"]["branch"] == reference
                && plan["cache"]["write"] == false
                && plan.get("sha").is_none() => {}
        _ => return Err("工作流分支与派发用途或协议不符".into()),
    }
    Ok(json!({
        "ref": reference,
        "return_run_details": true,
        "inputs": {"plan": serde_json::to_string(plan)?},
    }))
}

fn warmup_dispatch(
    schedule: &Value,
    platform: &Platform,
    kind: Kind,
    grant: &Value,
    plan: &mut Value,
) -> Result<bool> {
    let choice = &schedule["decisions"][platform.name];
    let pipeline = match kind {
        Kind::Standard => "sccache",
        Kind::Mbx => "mbx",
    };
    if choice["repo"] != mapping::repository_id(platform, kind)?
        || choice["platform"] != platform.name
        || plan["platform"] != platform.name
        || plan["line"] != "main"
        || plan["pipeline"] != pipeline
        || plan["trigger"] != "warmup"
        || plan["stages"] != json!(["setup", "compile"])
    {
        return Err("保活记录物理库或阶段不符".into());
    }
    match choice["action"].as_str() {
        Some("skip") => Ok(false),
        Some("keep") => {
            let protected = choice["protected"].as_array().ok_or("保活缺少库存")?;
            let plan_hash = super::fingerprint::sha(&serde_json::to_vec(plan)?);
            let selection = json!([choice["repo"], plan_hash, choice["statuses"], protected]);
            if choice["plan"] != plan_hash
                || choice["selection"] != super::fingerprint::sha(&serde_json::to_vec(&selection)?)
            {
                return Err("保活计划或临期对象已变化".into());
            }
            let mut near = false;
            for part in ["deps", "compiler"] {
                let item = &choice["statuses"][part];
                if item["state"] == "near" {
                    if item["id"].as_u64().is_none_or(|id| id == 0)
                        || !protected.contains(&item["id"])
                        || (part == "compiler" && kind == Kind::Mbx)
                    {
                        return Err("临期对象与本库库存不符".into());
                    }
                    near = true;
                }
            }
            if !near || !grant.is_null() || !plan["storage"].is_null() || choice["upper"] != 0 {
                return Err("只读保活需要临期对象且不能持有写入预留".into());
            }
            plan["cache"]["write"] = json!(false);
            Ok(true)
        }
        Some("compile") if grant.is_null() => Ok(false),
        Some("compile")
            if grant["caller"] == schedule["caller"]
                && grant["repo"] == choice["repo"]
                && grant["plan"] == choice["plan"]
                && grant["ceiling"].as_u64().is_some_and(|n| n > 0)
                && plan["cache"]["write"] == true =>
        {
            Ok(true)
        }
        _ => Err("预热选择与存储预留不符".into()),
    }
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
        pipeline: first["pipeline"]
            .as_str()
            .ok_or("计划缺少流水线")?
            .to_owned(),
        trigger: first["trigger"]
            .as_str()
            .ok_or("计划缺少触发方式")?
            .to_owned(),
        reference: reference.clone(),
        runs: Vec::new(),
    };
    fs::create_dir_all(root.join("target"))?;
    let shared = push::prepare(root, &dispatch, &plans, kind, platform.is_none())?;
    let warmup: Value = if dispatch.trigger == "warmup" && platform.is_none() {
        let schedule: Value =
            serde_json::from_slice(&fs::read(root.join("target/ci-warmup.json"))?)?;
        let caller = &schedule["caller"];
        if caller["sha"] != dispatch.sha
            || caller["attempt"] != 1
            || caller["run_id"] != env::var("GITHUB_RUN_ID")?.parse::<u64>()?
        {
            return Err("预热计划与当前批次不符".into());
        }
        schedule
    } else {
        Value::Null
    };
    let grants = root.join("target/storage-grants.json");
    let grants = if grants.is_file() && platform.is_none() {
        serde_json::from_slice::<Value>(&fs::read(grants)?)?
    } else {
        Value::Null
    };
    for (platform, mut plan) in plans {
        let repo = kind.worker(org, platform);
        let mut run = WorkerRun {
            repo,
            platform: platform.name.to_owned(),
            id: None,
            conclusion: None,
            worker_sha: None,
            seconds: None,
        };
        if shared.contains(&run.platform) {
            dispatch.runs.push(run);
            save_state(root, &dispatch)?;
            continue;
        }
        let grant = &grants[platform.name];
        if !warmup.is_null() && !warmup_dispatch(&warmup, platform, kind, grant, &mut plan)? {
            continue;
        }
        if plan["cache"]["write"] == true
            && grant["caller"]["sha"] == dispatch.sha
            && grant["caller"]["run_id"]
                .as_u64()
                .is_some_and(|n| env::var("GITHUB_RUN_ID").is_ok_and(|id| id == n.to_string()))
        {
            plan["storage"] = grant.clone();
        } else {
            plan["cache"]["write"] = json!(false);
        }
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
    save_state(root, &dispatch)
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
    if push::resume(root, &mut state)? {
        save_state(root, &state)?;
        if let Ok(path) = env::var("GITHUB_OUTPUT") {
            writeln!(OpenOptions::new().append(true).open(path)?, "pending=true")?;
        }
        return Ok(());
    }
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
            if let Ok(path) = env::var("GITHUB_OUTPUT") {
                let mut output = OpenOptions::new().append(true).open(path)?;
                writeln!(output, "pending={pending}")?;
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(25));
    }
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

pub(super) fn report(root: &Path) -> Result {
    let state = serde_json::from_slice(&fs::read(root.join(STATE))?)?;
    super::reports::record_dispatch(root, state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warmup_dispatch_requires_a_matching_reservation_only_for_compile() {
        let root = std::env::current_dir().unwrap();
        let python = if cfg!(windows) { "python" } else { "python3" };
        let cases = capture(command(root.parent().unwrap(), python).args([
            "-I",
            "-B",
            "xtask/src/ci/test_storage.py",
            "--keep-cases",
        ]))
        .unwrap();
        let cases: Value = serde_json::from_slice(&cases.stdout).unwrap();
        for platform in PLATFORMS {
            for kind in [Kind::Standard, Kind::Mbx] {
                let repo = mapping::repository_id(platform, kind).unwrap();
                let case = &cases[repo.to_string()];
                let grant = json!({
                    "repo": repo, "caller": {"run_id": 1},
                    "plan": case["choice"]["plan"], "ceiling": 1
                });
                let mut schedule = json!({"caller": grant["caller"], "decisions": {}});
                let mut plan = case["plan"].clone();
                schedule["decisions"][platform.name] = case["choice"].clone();
                assert_eq!(case["choice"]["action"], "keep");
                let select = |s: &Value, g: &Value, p: &mut Value| -> Result<bool> {
                    warmup_dispatch(s, platform, kind, g, p)
                };
                schedule["decisions"][platform.name]["action"] = json!("skip");
                assert!(!select(&schedule, &grant, &mut plan).unwrap());
                schedule["decisions"][platform.name]["action"] = json!("compile");
                assert!(!select(&schedule, &Value::Null, &mut plan).unwrap());
                assert!(select(&schedule, &grant, &mut plan).unwrap());
                let mut other = grant.clone();
                other["repo"] = json!(0);
                assert!(select(&schedule, &other, &mut plan).is_err());
                schedule["decisions"][platform.name]["action"] = json!("keep");
                assert!(select(&schedule, &grant, &mut plan).is_err());
                let mut wrong = schedule.clone();
                let choice = &mut wrong["decisions"][platform.name];
                assert_eq!(choice["protected"], json!([17, 18]));
                choice["statuses"]["deps"]["id"] = json!(18);
                assert!(select(&wrong, &Value::Null, &mut plan).is_err());
                let mut stale = plan.clone();
                stale["cache"]["deps"]["key"] = json!("previous");
                assert!(select(&schedule, &Value::Null, &mut stale).is_err());
                for (key, value) in [
                    ("repo", json!(0)),
                    ("upper", json!(1)),
                    ("selection", Value::Null),
                    ("protected", json!([18])),
                    ("statuses", json!({"deps":{"id":17,"state":"healthy"}})),
                ] {
                    let mut invalid = schedule.clone();
                    invalid["decisions"][platform.name][key] = value;
                    assert!(select(&invalid, &Value::Null, &mut plan).is_err());
                }
                assert!(select(&schedule, &Value::Null, &mut plan).unwrap());
                assert_eq!(plan["cache"]["write"], false);
                assert_eq!(plan["stages"], json!(["setup", "compile"]));
                plan["stages"] = json!(["setup", "compile", "test"]);
                assert!(select(&schedule, &Value::Null, &mut plan).is_err());
            }
        }
    }

    #[test]
    fn preflight_rereads_the_same_get_only_on_transient_status() {
        let mut calls = 0;
        let value = read_json(
            || {
                calls += 1;
                if calls == 1 {
                    return Err("gh: HTTP 503".into());
                }
                Ok(br#"{"id":42}"#.to_vec())
            },
            |delay| assert_eq!(delay.as_secs(), 2),
        )
        .unwrap();
        assert_eq!(value["id"], 42);
        assert_eq!(calls, 2);
        for (error, expected) in [
            ("gh: HTTP 503", 5),
            ("gh: Service unavailable (HTTP 502)", 5),
            ("gh: Forbidden (HTTP 403)", 1),
            ("gh: HTTP 404", 1),
        ] {
            let mut count = 0;
            let result = read_json(
                || {
                    count += 1;
                    Err(error.into())
                },
                |_| {},
            );
            assert!(result.is_err());
            assert_eq!(count, expected);
        }
        assert!(read_json(|| Ok(b"bad json".to_vec()), |_| panic!()).is_err());
    }

    #[test]
    fn every_bootstrap_uses_its_own_runner_budget() {
        use crate::ci::plan::candidate::REPOSITORY;
        for kind in [Kind::Standard, Kind::Mbx] {
            for p in PLATFORMS {
                let jobs = if p.image.is_some() { 2 } else { 1 };
                let count = |s: &str| {
                    assert!(!s.contains("CARGO_BUILD_JOBS:") && !s.contains("@PROBE_JOBS@"));
                    assert!(!s.contains("sh xtask/src/ci/jobs.sh"));
                    s.matches("CM bootstrap cpu_source=$cm_source logical_cpu=")
                        .count()
                };
                assert_eq!(count(&render_test(REPOSITORY, p, kind).unwrap()), jobs);
                assert_eq!(count(&render(REPOSITORY, p, kind).unwrap()), jobs * 2);
            }
        }
    }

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
        assert!(mbx.contains("save-on-workflow-dispatch: false"));
        assert!(!standard.contains("|| steps.restore-sccache.outputs"));
        for template in [&mbx, &standard] {
            assert!(template.contains("steps.admit.outputs.deps == 'true'"));
            assert!(template.contains("cargo xtask ci cache admit"));
        }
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
    fn macos_builds_get_the_longer_timeout_and_all_standard_targets_share() {
        use crate::ci::plan::candidate::REPOSITORY;
        fn timeout(yaml: &str) -> &str {
            yaml.lines()
                .find_map(|line| line.trim().strip_prefix("timeout-minutes: "))
                .unwrap()
        }
        for kind in [Kind::Standard, Kind::Mbx] {
            for platform in PLATFORMS {
                let test = render_test(REPOSITORY, platform, kind).unwrap();
                let expected = match platform.name {
                    "macos-arm64" | "macos-x64" => "180",
                    _ => "100",
                };
                assert_eq!(timeout(&test), expected);
                let production = render(REPOSITORY, platform, kind).unwrap();
                assert_eq!(timeout(&production), expected);
                assert!(!production.contains("@TIMEOUT_MINUTES@"));
                let shared = production.split_once("\n  verify:\n");
                assert!(shared.is_some());
                if let Some((_, jobs)) = shared {
                    assert_eq!(timeout(jobs), expected);
                    let (_, delivery) = jobs.split_once("\n  delivery:\n").unwrap();
                    assert_eq!(timeout(delivery), "20");
                    assert_eq!(
                        delivery.contains("path: release/cm-"),
                        kind == Kind::Standard
                    );
                    assert!(delivery.contains("name: cache-report"));
                    assert!(!delivery.contains("@OFFICIAL_PACKAGE@"));
                }
            }
        }
    }

    #[test]
    fn every_test_entry_executes_its_own_guard_before_checkout() {
        use crate::ci::plan::candidate::{REPOSITORY, make, tests::example};
        let repo = crate::ci::plan_fixture();
        let root = repo.path();
        let scratch = tempfile::tempdir().unwrap();
        let check = scratch.path().join("guard.py");
        let input = scratch.path().join("plan.json");
        let python = if cfg!(windows) { "python" } else { "python3" };
        for kind in [Kind::Standard, Kind::Mbx] {
            let request = example(root, kind);
            for platform in PLATFORMS {
                let yaml = render_test(REPOSITORY, platform, kind).unwrap();
                assert!(yaml.contains("cache-mode: read"));
                assert!(yaml.contains("steps.guard.outputs.deps == 'true'"));
                assert!(yaml.contains("steps.guard.outputs.compiler == 'true'"));
                if kind == Kind::Mbx {
                    assert!(yaml.contains("empty-volume-fallback: false"));
                    assert!(yaml.contains("save-on-workflow-dispatch: false"));
                }
                let index = |needle: &str| yaml.find(needle).unwrap();
                assert!(index("id: compile") < index("id: units"));
                assert!(index("id: units") < index("id: test"));
                assert!(yaml.contains("steps.units.outputs.artifact-id"));
                assert!(yaml.contains("steps.units.outputs.artifact-digest"));
                assert!(!yaml.contains("ci-output/*.tar.gz"));
                assert!(yaml.contains("actions: read"));
                for forbidden in [
                    "actions: write",
                    "contents: write",
                    "cache/save@",
                    "cache prune",
                    "persist-credentials: true",
                    "@SOURCE@",
                    "@PLATFORM@",
                    "@POLICY@",
                ] {
                    assert!(!yaml.contains(forbidden), "{forbidden}");
                }
                let (prefix, check_and_build) = yaml.split_once("<<'CM_VERIFY'\n").unwrap();
                let (guard, build) = check_and_build
                    .split_once("\n          CM_VERIFY\n")
                    .unwrap();
                assert!(!prefix.contains("actions/checkout"));
                assert!(!prefix.contains("actions/cache"));
                assert!(build.contains("actions/checkout"));
                let script = guard
                    .lines()
                    .map(|line| line.strip_prefix("          ").unwrap_or(line))
                    .collect::<Vec<_>>()
                    .join("\n");
                fs::write(&check, script).unwrap();
                let plan = make(root, platform, kind, request.clone()).unwrap();
                assert!(dispatch_body("main", &plan).is_err());
                assert!(dispatch_body("ci-test", &plan).is_ok());
                let mut forged = plan.clone();
                forged["schema"] = json!(1);
                forged["trigger"] = json!("push");
                forged["sha"] = plan["source"]["sha"].clone();
                assert!(dispatch_body("main", &forged).is_err());
                fs::write(&input, serde_json::to_vec(&plan).unwrap()).unwrap();
                let mut verify =
                    command(std::env::current_dir().unwrap().parent().unwrap(), python);
                verify
                    .args(["-I", "xtask/src/ci/test_guard.py"])
                    .arg(&check)
                    .arg(&input);
                capture(&mut verify).unwrap();
            }
        }
    }

    #[test]
    fn dispatch_sends_only_the_plan() {
        let plan =
            json!({"schema":1, "trigger":"tag", "sha": "1".repeat(40), "cache": {"write": false}});
        let body = dispatch_body("main", &plan).unwrap();
        assert!(dispatch_body("ci-test", &plan).is_err());
        assert_eq!(body["ref"], "main");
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
