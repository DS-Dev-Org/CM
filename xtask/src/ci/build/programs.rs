// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 编译阶段生成的测试程序清单是后续阶段唯一的执行入口。
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Cache, Platform, Result, TEST_MODS, host_binary, meter, nextest, recipe};
use crate::ci::fingerprint::{self, Fingerprint, Unit, hash_file};

pub(super) const MANIFEST: &str = "target/ci-programs.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::ci) struct Program {
    pub fingerprint: Fingerprint,
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub restored: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nextest: Option<Value>,
}

pub(in crate::ci) type Programs = BTreeMap<String, Program>;

impl Program {
    pub(super) fn record(root: &Path, fp: Fingerprint, path: &Path) -> Result<Self> {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.len() == 0 {
            return Err("编译没有生成常规程序文件".into());
        }
        let file = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("程序路径不是 UTF-8")?
            .replace('\\', "/");
        let mut item = Self {
            fingerprint: fp,
            file,
            sha256: hash_file(path)?,
            size: meta.len(),
            restored: None,
            nextest: None,
        };
        if matches!(item.fingerprint.unit, Unit::Test { .. }) {
            item.nextest = Some(nextest::descriptor(root, &item)?);
        }
        item.path(root)?;
        Ok(item)
    }

    pub(in crate::ci) fn path(&self, root: &Path) -> Result<PathBuf> {
        let file = Path::new(&self.file);
        let valid = match &self.fingerprint.unit {
            Unit::Host => {
                let platform = Platform::find(
                    self.fingerprint
                        .inputs
                        .get("platform")
                        .ok_or("缺失目标平台")?,
                )?;
                let path = host_binary(&root.join("target/upstream/codex/codex-rs"), platform);
                root.join(file) == path
            }
            Unit::Mod { name } => {
                let stem = name.replace('-', "_");
                let filename = match self.fingerprint.inputs.get("platform").map(String::as_str) {
                    Some(p) if p.starts_with("windows-") => format!("{stem}.dll"),
                    Some(p) if p.starts_with("linux-") => format!("lib{stem}.so"),
                    Some(p) if p.starts_with("macos-") => format!("lib{stem}.dylib"),
                    _ => return Err("缺失测试 mod 平台".into()),
                };
                self.file == format!("target/cm-test-mods/debug/{filename}")
            }
            Unit::Test { target, .. } => nextest::valid_path(target, &self.file),
            Unit::AuthorCli => {
                self.file == format!("target/ci-workspace/{}", nextest::author_binary())
            }
        };
        if !valid
            || self
                .file
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == "..")
            || self.file.contains(['\\', ':'])
            || !file.components().all(|p| matches!(p, Component::Normal(_)))
        {
            return Err("测试程序路径越界".into());
        }
        Ok(root.join(file))
    }

    pub(in crate::ci) fn verify(&self, root: &Path) -> Result<PathBuf> {
        let path = self.path(root)?;
        let meta = path.symlink_metadata()?;
        if !meta.is_file()
            || !path.canonicalize()?.starts_with(root.canonicalize()?)
            || meta.len() != self.size
            || hash_file(&path)? != self.sha256
        {
            return Err(format!("程序文件或摘要不符 {}", self.file).into());
        }
        Ok(path)
    }
}

fn record(root: &Path, programs: &Programs) -> Result {
    let mut f = tempfile::NamedTempFile::new_in(root.join("target"))?;
    serde_json::to_writer_pretty(&mut f, programs)?;
    f.persist(root.join(MANIFEST))?;
    Ok(())
}

fn missing<'a>(units: &'a [Fingerprint], programs: &Programs) -> Vec<&'a Fingerprint> {
    units
        .iter()
        .filter(|fp| {
            !fp.unknown.is_empty()
                || programs
                    .get(&fp.unit.key())
                    .is_none_or(|p| p.fingerprint != **fp)
        })
        .collect()
}

pub(super) fn prepare(
    root: &Path,
    upstream: &Path,
    platform: &Platform,
    mode: Cache,
    report: &mut Value,
) -> Result {
    let plan = env::var("CM_PLAN")
        .ok()
        .map(|s| serde_json::from_str::<Value>(&s))
        .transpose()?;
    let (mut cmd, mut inputs) = super::host_release::plan(root, upstream, platform, mode, report)?;
    // 只给 Linux 运行包构建随附的沙箱。日常 GNU 冒烟继续使用系统 bwrap。
    if platform.image.is_some()
        && let Some(stages) = plan.as_ref().and_then(|p| p["stages"].as_array())
        && stages.iter().any(|stage| stage == "package")
    {
        let digest = super::host_release::bundle(upstream, platform, &mut cmd, report)?;
        inputs.insert("upstream/CODEX_BWRAP_SHA256".into(), digest);
    }
    let mut units =
        fingerprint::inventory_with_host(root, platform, mode.name(), Some(upstream), inputs)?;
    if let Some(plan) = plan
        && plan["schema"] == 3
    {
        let selected = plan["units"].as_object().ok_or("缺少计划目标")?;
        report["request"] = plan["request"].clone();
        report["generation"] = plan["generation"].clone();
        report["role"] = plan["role"].clone();
        if plan["role"] == "produce" {
            units.retain(|fp| selected.contains_key(&fp.unit.key()));
        } else if super::workspace_only(&plan) {
            // 只放宽 Host 的就绪顺序。测试、动态库及作者辅助程序仍需逐项齐备。
            units.retain(|fp| !matches!(fp.unit, Unit::Host));
            report["workspace_only"] = json!(true);
        } else if plan["role"] != "accept" {
            return Err("未登记的构建角色".into());
        }
        if selected.is_empty()
            || units.len() != selected.len()
            || units
                .iter()
                .any(|fp| !selected.contains_key(&fp.unit.key()))
        {
            return Err("计划与目标不符".into());
        }
    }
    let available = super::artifacts::recover(root, &units, report)?;
    // 已验证的恢复记录始终保留源指纹。当前机器的差异单独存入报告。
    for fp in &mut units {
        if let Some(program) = available.get(&fp.unit.key()) {
            *fp = program.fingerprint.clone();
        }
    }
    assemble_with_host(root, cmd, platform, mode, report, &units, available)
}

// 只约束冷测中 Host 子进程的 Git 传输，避免首次拉取上游或子模块时耗尽整个作业。
fn host_fetch(cmd: &mut Command, platform: &Platform, cold: bool) {
    if cold && platform.name.starts_with("linux-") {
        cmd.env("CARGO_NET_GIT_FETCH_WITH_CLI", "true")
            .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
            .env("GIT_HTTP_LOW_SPEED_TIME", "120");
        println!("CM cold Host fetch: system Git, HTTP low speed < 1 B/s for 120 s");
    }
}

pub(super) fn assemble(
    root: &Path,
    upstream: &Path,
    platform: &Platform,
    mode: Cache,
    report: &mut Value,
    units: &[Fingerprint],
    programs: Programs,
) -> Result {
    if root.join("upstream.toml").try_exists()? {
        return Err("独立矩阵夹具不能编译 Codex".into());
    }
    let cmd = recipe::host(root, upstream, platform, mode)?;
    assemble_with_host(root, cmd, platform, mode, report, units, programs)
}

fn assemble_with_host(
    root: &Path,
    mut cmd: Command,
    platform: &Platform,
    mode: Cache,
    report: &mut Value,
    units: &[Fingerprint],
    mut programs: Programs,
) -> Result {
    programs.retain(|key, p| {
        units
            .iter()
            .any(|u| u.unit.key() == *key && u.unknown.is_empty() && *u == p.fingerprint)
    });
    nextest::filter(root, &mut programs, report)?;
    let cargo = nextest::cargo_metadata(root)?;
    report["programs"] = json!({});
    for (key, program) in &programs {
        program.verify(root)?;
        report["programs"][key] = json!({"action":"restored","size":program.size,"fingerprint":program.fingerprint.digest,"sha256":program.sha256,"source":program.restored});
    }
    let needed = missing(units, &programs);
    if report["role"] == "accept" && !needed.is_empty() {
        report["missing_units"] = json!(needed.iter().map(|fp| fp.unit.key()).collect::<Vec<_>>());
        super::save_report(root, report)?;
        return Err("验收程序未齐备，必须回到调度器准备，禁止验收时补编".into());
    }
    report["compile_counts"] = json!({});
    report["compiler_runs"] = json!([]);
    report["build_inputs"] = json!({});
    for unit in units {
        report["compile_counts"][unit.unit.key()] = json!(0);
        report["build_inputs"][unit.unit.key()] =
            json!({"version":unit.version,"inputs":unit.inputs,"unknown":unit.unknown});
    }
    super::save_report(root, report)?;
    let mut test_files = BTreeMap::new();
    let all_tests = cargo["packages"]
        .as_array()
        .ok_or("包清单缺失")?
        .iter()
        .filter_map(|p| p["targets"].as_array())
        .flatten()
        .filter(|t| t["test"] == true)
        .count();
    let test_targets: Vec<_> = needed
        .iter()
        .copied()
        .filter(|u| matches!(u.unit, Unit::Test { .. }))
        .collect();
    let mut upload = super::artifacts::Index::from_env()?;
    let mut staged_us = 0_u128;
    if let Some(index) = &mut upload {
        index.required = units.iter().map(|fp| fp.unit.key()).collect();
        index.environment = report["environments"]["worker"].clone();
    }
    let mut sorted = needed;
    let mut batches = super::batches::plan(&test_targets, all_tests);
    sorted.sort_by_key(|u| matches!(u.unit, Unit::Host));
    record(root, &programs)?;
    for fp in sorted {
        let start = Instant::now();
        let key = fp.unit.key();
        let path = match &fp.unit {
            Unit::Host => {
                let cold = env::var("CM_TEST_COLD").as_deref() == Ok("true");
                host_fetch(&mut cmd, platform, cold);
                let observe = report["host_release"].is_object();
                if observe {
                    // 原始编译与链接命令只通过管道交给白名单解析器。
                    cmd.env("RUSTC_LOG", "rustc_codegen_ssa::back::link=info")
                        .env("CARGO_TERM_VERBOSE", "true")
                        .env("CARGO_TERM_COLOR", "never")
                        .stderr(Stdio::piped());
                }
                let output = meter::launch(root, report, vec![key.clone()], &mut cmd)?;
                let binary = host_binary(cmd.get_current_dir().ok_or("缺少 Host 目录")?, platform);
                if observe {
                    super::host_release::separate(root, &binary, platform, report, &output.stderr)?;
                }
                binary
            }
            Unit::Mod { name } => {
                meter::launch(
                    root,
                    report,
                    vec![key.clone()],
                    &mut recipe::test_mod(root, platform, mode, &root.join(&fp.dir))?,
                )?;
                let filename = format!(
                    "{}{}{}",
                    env::consts::DLL_PREFIX,
                    name.replace('-', "_"),
                    env::consts::DLL_SUFFIX
                );
                root.join(TEST_MODS).join("debug").join(filename)
            }
            Unit::AuthorCli => root
                .join("target/ci-workspace")
                .join(nextest::author_binary()),
            Unit::Test { .. } => {
                if let Some(inputs) = batches.remove(&key) {
                    for (unit, file) in
                        nextest::compile(root, platform, mode, &cargo, &inputs, report)?
                    {
                        if test_files.insert(unit, file).is_some() {
                            return Err("重复生成测试程序".into());
                        }
                    }
                }
                test_files
                    .remove(&key)
                    .ok_or_else(|| format!("未找到编译出的测试程序 {key}"))?
            }
        };
        let program = Program::record(root, fp.clone(), &path)?;
        if report["compile_counts"][&key] != 1 {
            return Err(format!("未单次启动编译 {key}").into());
        }
        report["programs"][&key] = json!({
            "action":"compiled","size":program.size,"fingerprint":fp.digest,"unknown":fp.unknown,"sha256":program.sha256,
            "seconds":start.elapsed().as_secs_f64()
        });
        if let Some(index) = &mut upload {
            let begin = Instant::now();
            let result = index
                .stage(root, &program)
                .and_then(|()| super::artifacts::publish_output(index));
            staged_us += begin.elapsed().as_micros();
            if let Err(error) = result {
                report["programs"][&key]["upload_error"] = json!(error.to_string());
                eprintln!("准备可复用测试产物失败 {error}");
            }
        }
        programs.insert(key, program);
        record(root, &programs)?;
    }
    report["transfers"]["recovered_bytes"] = json!(
        programs
            .values()
            .filter(|p| p.restored.is_some())
            .map(|p| p.size)
            .sum::<u64>()
    );
    report["transfers"]["stage_and_verify_us"] = json!(staged_us);
    report["transfers"]["staged_bytes"] = json!(
        upload
            .as_ref()
            .map(|index| index.programs.values().map(|p| p.size).sum::<u64>())
            .unwrap_or(0)
    );
    report["manifest_sha256"] = json!(hash_file(&root.join(MANIFEST))?);
    if programs.len() != units.len()
        || !batches.is_empty()
        || !test_files.is_empty()
        || units.iter().any(|fp| {
            programs
                .get(&fp.unit.key())
                .is_none_or(|p| p.fingerprint != *fp)
        })
    {
        return Err("编译单元不完整".into());
    }
    if platform.reference.ends_with("-apple-darwin") {
        let expected = if platform.target().is_some() {
            "x86_64"
        } else {
            "arm64"
        };
        for (name, p) in &programs {
            let actual = super::capture(
                super::command(root, "lipo")
                    .arg("-archs")
                    .arg(p.path(root)?),
            )?;
            if std::str::from_utf8(&actual.stdout)?.trim() != expected {
                return Err(format!("{name} 不符合 {expected} 的单架构构建要求").into());
            }
        }
        println!(
            "CM verified {} Mach-O programs for {expected}",
            programs.len()
        );
    }
    crate::ci::environment::imports(root, report)?;
    if report["role"] == "produce" {
        return Ok(());
    }
    nextest::compose(root, platform, &cargo, &programs, report)
}

pub(super) fn load(root: &Path) -> Result<Programs> {
    load_for(root, false)
}

fn load_for(root: &Path, workspace: bool) -> Result<Programs> {
    let raw = fs::read(root.join(MANIFEST))?;
    let report: Value = serde_json::from_slice(&fs::read(root.join(super::REPORT))?)?;
    if report["manifest_sha256"] != fingerprint::sha(&raw) {
        return Err("程序清单与编译记录不一致".into());
    }
    let items: Programs = serde_json::from_slice(&raw)?;
    if !(items.contains_key("host") || workspace && report["workspace_only"] == true)
        || !items
            .values()
            .any(|x| matches!(x.fingerprint.unit, Unit::Test { .. }))
    {
        return Err("缺少 Host 或测试程序".into());
    }
    for (key, item) in &items {
        if *key != item.fingerprint.unit.key() {
            return Err("测试程序身份不符".into());
        }
        item.verify(root)?;
    }
    Ok(items)
}

pub(super) fn run(root: &Path, platform: &Platform, report: &mut Value) -> Result {
    let programs = load_for(root, true)?;
    nextest::verify(root, report)?;
    let helper = nextest::author_helper(root, platform, &programs)?;
    let args = [
        "--cargo-metadata",
        nextest::CARGO,
        "--binaries-metadata",
        nextest::BINARIES,
    ];
    super::super::rust_tests::worker(root, platform, &args, helper.as_deref(), report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_cold_linux_hosts_change_git_transport() {
        let repo = tempfile::tempdir().unwrap();
        fs::write(
            repo.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel='1.95.0'\n",
        )
        .unwrap();
        for platform in crate::ci::PLATFORMS {
            for mode in [Cache::Sccache, Cache::Mbx] {
                for cold in [true, false] {
                    let host = || recipe::host(repo.path(), repo.path(), platform, mode).unwrap();
                    let mut cmd = host();
                    let mut expected = host();
                    if cold && matches!(platform.name, "linux-x64" | "linux-arm64") {
                        expected
                            .env("CARGO_NET_GIT_FETCH_WITH_CLI", "true")
                            .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
                            .env("GIT_HTTP_LOW_SPEED_TIME", "120");
                    }
                    host_fetch(&mut cmd, platform, cold);
                    assert!(cmd.get_args().eq(expected.get_args()));
                    assert!(cmd.get_envs().eq(expected.get_envs()));
                }
            }
        }
    }
}
