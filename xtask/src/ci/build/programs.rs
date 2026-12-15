// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 编译阶段生成的测试程序清单是后续阶段唯一的执行入口。
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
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
                file.starts_with("target/upstream/codex/codex-rs/target")
                    && matches!(
                        file.file_name().and_then(|n| n.to_str()),
                        Some("cm" | "cm.exe")
                    )
            }
            Unit::Mod { .. } => file.starts_with("target/cm-test-mods/debug"),
            Unit::Test { target, .. } => nextest::valid_path(target, &self.file),
            Unit::AuthorCli => {
                self.file == format!("target/ci-workspace/{}", nextest::author_binary())
            }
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
    nextest::filter(root, &mut programs, report)?;
    let cargo = nextest::cargo_metadata(root)?;
    report["programs"] = json!({});
    for (key, program) in &programs {
        program.verify(root)?;
        report["programs"][key] = json!({"action":"restored","size":program.size,"fingerprint":program.fingerprint.digest,"sha256":program.sha256,"source":program.restored});
    }
    let needed = missing(units, &programs);
    report["compile_counts"] = json!({});
    report["compiler_runs"] = json!([]);
    for unit in units {
        report["compile_counts"][unit.unit.key()] = json!(0);
    }
    super::save_report(root, report)?;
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
                meter::launch(
                    root,
                    report,
                    vec![key.clone()],
                    &mut recipe::host(root, upstream, platform, mode)?,
                )?;
                host_binary(upstream, platform)
            }
            Unit::Mod { name } => {
                meter::launch(
                    root,
                    report,
                    vec![key.clone()],
                    &mut recipe::test_mod(root, platform, mode, &root.join(&fp.dir)),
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
                if test_files.is_empty() {
                    let inputs = if test_targets.len() == all_tests {
                        test_targets.as_slice()
                    } else {
                        std::slice::from_ref(&fp)
                    };
                    test_files = nextest::compile(root, platform, mode, &cargo, inputs, report)?;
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
    report["transfers"]["recovered_bytes"] = json!(
        programs
            .values()
            .filter(|p| p.restored.is_some())
            .map(|p| p.size)
            .sum::<u64>()
    );
    report["transfers"]["staged_bytes"] = json!(
        upload
            .as_ref()
            .map(|index| index.programs.values().map(|p| p.size).sum::<u64>())
            .unwrap_or(0)
    );
    report["manifest_sha256"] = json!(hash_file(&root.join(MANIFEST))?);
    if programs.len() != units.len()
        || !test_files.is_empty()
        || units.iter().any(|fp| {
            programs
                .get(&fp.unit.key())
                .is_none_or(|p| p.fingerprint != *fp)
        })
    {
        return Err("编译单元不完整".into());
    }
    nextest::compose(root, platform, &cargo, &programs, report)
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

pub(super) fn run(root: &Path, platform: &Platform, report: &mut Value) -> Result {
    let programs = load(root)?;
    nextest::verify(root, report)?;
    let helper = programs
        .get("aux-cargo-cm")
        .map(|p| p.verify(root))
        .transpose()?;
    let args = [
        "--cargo-metadata",
        nextest::CARGO,
        "--binaries-metadata",
        nextest::BINARIES,
    ];
    super::super::rust_tests::worker(root, platform, &args, helper.as_deref(), report)
}
