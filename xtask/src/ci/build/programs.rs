// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 编译阶段生成的测试程序清单是后续阶段唯一的执行入口。
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Cache, Platform, Result, TEST_MODS, command, compile_mod, compile_upstream, host_binary,
    run_command, windows_temp,
};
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
}

pub(in crate::ci) type Programs = BTreeMap<String, Program>;

impl Program {
    fn record(root: &Path, fp: Fingerprint, path: &Path) -> Result<Self> {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.len() == 0 {
            return Err("编译没有生成常规程序文件".into());
        }
        let file = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("程序路径不是 UTF-8")?
            .replace('\\', "/");
        let item = Self {
            fingerprint: fp,
            file,
            sha256: hash_file(path)?,
            size: meta.len(),
            restored: None,
        };
        item.path(root)?;
        Ok(item)
    }

    pub(in crate::ci) fn path(&self, root: &Path) -> Result<PathBuf> {
        let file = Path::new(&self.file);
        let valid = match &self.fingerprint.unit {
            Unit::Host => {
                file.starts_with("target/upstream/codex/codex-rs/target")
                    && matches!(
                        file.file_name().and_then(|n| n.to_str()),
                        Some("cm" | "cm.exe")
                    )
            }
            Unit::Bwrap => {
                file.starts_with("target/upstream/codex/codex-rs/target")
                    && file.file_name().is_some_and(|n| n == "bwrap")
            }
            Unit::Mod { .. } => file.starts_with("target/cm-test-mods/debug"),
            Unit::Test { .. } => file.starts_with("target/ci-workspace/debug/deps"),
        };
        if !valid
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

fn tests(
    root: &Path,
    platform: &Platform,
    mode: Cache,
    selected: &[&Fingerprint],
) -> Result<BTreeMap<String, PathBuf>> {
    let mut cmd = mode.cargo(root, platform, root);
    cmd.args([
        "test",
        "--locked",
        "--no-run",
        "--message-format=json-render-diagnostics",
    ])
    .env("CARGO_TARGET_DIR", root.join("target/ci-workspace"))
    .stdout(Stdio::piped());
    if selected.len() == 1 {
        let Unit::Test {
            package,
            target,
            kind_name,
        } = &selected[0].unit
        else {
            return Err("缺少工作区测试目标".into());
        };
        cmd.args(["-p", package]);
        match kind_name.as_str() {
            "test" => cmd.args(["--test", target]),
            "bin" => cmd.args(["--bin", target]),
            "lib" | "proc-macro" => cmd.arg("--lib"),
            _ => return Err(format!("不支持的测试目标 {kind_name}").into()),
        };
    } else {
        cmd.arg("--workspace");
    }
    let mut child = cmd.spawn()?;
    let out = child.stdout.take().ok_or("Cargo 测试程序清单不可用")?;
    let mut results = BTreeMap::new();
    for line in BufReader::new(out).lines() {
        let line = line?;
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            eprintln!("{line}");
            continue;
        };
        if row["reason"] != "compiler-artifact" || row["profile"]["test"] != true {
            continue;
        }
        let (Some(path), Some(manifest)) =
            (row["executable"].as_str(), row["manifest_path"].as_str())
        else {
            continue;
        };
        for input in selected {
            let Unit::Test {
                target, kind_name, ..
            } = &input.unit
            else {
                continue;
            };
            if row["target"]["name"] == *target
                && row["target"]["kind"][0] == *kind_name
                && Path::new(manifest).ends_with(Path::new(&input.dir).join("Cargo.toml"))
            {
                results.insert(input.unit.key(), PathBuf::from(path));
            }
        }
    }
    if !child.wait()?.success() {
        return Err("工作区测试程序编译失败".into());
    }
    Ok(results)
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
    let units = fingerprint::inventory(root, platform, mode.name(), Some(upstream))?;
    let available = super::artifacts::recover(root, &units, report)?;
    assemble(root, upstream, platform, mode, report, &units, available)
}

pub(super) fn assemble(
    root: &Path,
    upstream: &Path,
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
    report["programs"] = json!({});
    for (key, program) in &programs {
        program.verify(root)?;
        report["programs"][key] = json!({"action":"restored","fingerprint":program.fingerprint.digest,"sha256":program.sha256,"source":program.restored});
    }
    let needed = missing(units, &programs);
    let mut compiled = BTreeMap::<String, u64>::new();
    let mut test_files = BTreeMap::new();
    let all_tests = units
        .iter()
        .filter(|u| matches!(u.unit, Unit::Test { .. }))
        .count();
    let test_targets: Vec<_> = needed
        .iter()
        .copied()
        .filter(|u| matches!(u.unit, Unit::Test { .. }))
        .collect();
    let mut upload = super::artifacts::Index::from_env()?;
    if let Some(index) = &mut upload {
        index.required = units.iter().map(|fp| fp.unit.key()).collect();
    }
    let mut sorted = needed;
    sorted.sort_by_key(|u| matches!(u.unit, Unit::Host));
    record(root, &programs)?;
    for fp in sorted {
        let start = Instant::now();
        let key = fp.unit.key();
        let path = match &fp.unit {
            Unit::Host => {
                compile_upstream(root, upstream, platform, mode, "codex-cli", "cm")?;
                host_binary(upstream, platform)
            }
            Unit::Bwrap => {
                compile_upstream(root, upstream, platform, mode, "codex-bwrap", "bwrap")?;
                host_binary(upstream, platform).with_file_name("bwrap")
            }
            Unit::Mod { name } => {
                compile_mod(root, platform, mode, &root.join(&fp.dir))?;
                let filename = format!(
                    "{}{}{}",
                    env::consts::DLL_PREFIX,
                    name.replace('-', "_"),
                    env::consts::DLL_SUFFIX
                );
                root.join(TEST_MODS).join("debug").join(filename)
            }
            Unit::Test { .. } => {
                if test_files.is_empty() {
                    let inputs = if test_targets.len() == all_tests {
                        test_targets.as_slice()
                    } else {
                        std::slice::from_ref(&fp)
                    };
                    test_files = tests(root, platform, mode, inputs)?;
                }
                test_files
                    .remove(&key)
                    .ok_or_else(|| format!("未找到编译出的测试程序 {key}"))?
            }
        };
        let program = Program::record(root, fp.clone(), &path)?;
        compiled.insert(key.clone(), 1);
        report["programs"][&key] = json!({
            "action":"compiled","fingerprint":fp.digest,"unknown":fp.unknown,"sha256":program.sha256,
            "seconds":start.elapsed().as_secs_f64()
        });
        if let Some(index) = &mut upload
            && let Err(error) = index
                .stage(root, &program)
                .and_then(|()| super::artifacts::publish_output(index))
        {
            report["programs"][&key]["upload_error"] = json!(error.to_string());
            eprintln!("准备可复用测试产物失败 {error}");
        }
        programs.insert(key, program);
        record(root, &programs)?;
    }
    for fp in units {
        compiled.entry(fp.unit.key()).or_insert(0);
    }
    report["compile_counts"] = json!(compiled);
    report["manifest_sha256"] = json!(hash_file(&root.join(MANIFEST))?);
    if programs.len() != units.len() {
        return Err("编译单元不完整".into());
    }
    Ok(())
}

pub(super) fn load(root: &Path) -> Result<Programs> {
    let raw = fs::read(root.join(MANIFEST))?;
    let report: Value = serde_json::from_slice(&fs::read(root.join(super::REPORT))?)?;
    if report["manifest_sha256"] != fingerprint::sha(&raw) {
        return Err("程序清单与编译记录不一致".into());
    }
    let items: Programs = serde_json::from_slice(&raw)?;
    if !items.contains_key("host")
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

pub(super) fn run(root: &Path, platform: &Platform) -> Result {
    let programs = load(root)?;
    let scratch = windows_temp(root, platform)?;
    for item in programs.values() {
        if !matches!(item.fingerprint.unit, Unit::Test { .. }) {
            continue;
        }
        let dir = root.join(&item.fingerprint.dir);
        if !dir.canonicalize()?.starts_with(root.canonicalize()?) {
            return Err("测试目录越界".into());
        }
        let mut cmd = command(&dir, item.path(root)?);
        cmd.env("CM_TEST_MODS_TARGET_DIR", root.join(TEST_MODS))
            .env("CM_HOST_FIXTURES_DIR", root.join("target/host-fixtures"));
        if let Some(temp) = &scratch {
            cmd.env("RUST_TEST_THREADS", "1")
                .envs([("TEMP", temp.path()), ("TMP", temp.path())]);
        }
        println!(
            "test {} cwd={} binary={} sha256={} prebuilt_mods={}",
            item.fingerprint.unit.key(),
            item.fingerprint.dir,
            item.file,
            item.sha256,
            TEST_MODS
        );
        run_command(&mut cmd)?;
    }
    Ok(())
}
