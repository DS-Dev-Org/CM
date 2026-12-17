// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 保留每个作业自己的环境记录。原生冒烟在独立机器运行，不能沿用容器中的快照。
use super::{Platform, Result, capture, command};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn prepare(
    root: &Path,
    platform: &Platform,
    pipeline: &str,
    native: bool,
    report: &mut Value,
) -> Result {
    once(platform, pipeline, native, report, || {
        let python = if cfg!(windows) { "python" } else { "python3" };
        let input = json!([platform.name, pipeline, platform.test_environment(), native]);
        let output = capture(command(root, python).args([
            "-I",
            "-B",
            "xtask/src/ci/environment.py",
            &input.to_string(),
        ]))?;
        Ok(serde_json::from_slice(&output.stdout)?)
    })
}

fn once(
    platform: &Platform,
    pipeline: &str,
    native: bool,
    report: &mut Value,
    probe: impl FnOnce() -> Result<Value>,
) -> Result {
    let phase = if native { "native-smoke" } else { "worker" };
    if report["environments"][phase].is_null() {
        let start = std::time::Instant::now();
        let mut record = probe()?;
        record["metrics"]["process_us"] = json!(start.elapsed().as_micros());
        println!("CI 环境 {phase} {}", record["metrics"]);
        report["environments"][phase] = record;
    }
    let row = &report["environments"][phase];
    if row["format"] != 1
        || row["identity"]["stage"] != phase
        || row["identity"]["platform"] != platform.name
        || row["identity"]["pipeline"] != pipeline
        || row["metrics"]["collections"] != 1
    {
        return Err("作业环境快照与计划不符".into());
    }
    Ok(())
}

pub(super) fn imports(root: &Path, report: &mut Value) -> Result {
    let identity = &report["environments"]["worker"]["identity"];
    if identity.is_object() {
        let start = std::time::Instant::now();
        let python = if cfg!(windows) { "python" } else { "python3" };
        let output = capture(command(root, python).args([
            "-I",
            "-B",
            "xtask/src/ci/environment.py",
            "--libraries",
            &identity.to_string(),
        ]))?;
        let libraries: Value = serde_json::from_slice(&output.stdout)?;
        if !libraries.as_object().is_some_and(|table| {
            report["programs"].as_object().is_some_and(|p| {
                table.len() == p.len() && table.keys().all(|key| p.contains_key(key))
            })
        }) {
            return Err("导入表与程序清单不符".into());
        }
        report["program_libraries"] = libraries;
        report["import_us"] = json!(start.elapsed().as_micros());
    }
    Ok(())
}

pub(super) fn restore(
    root: &Path,
    staging: &Path,
    plan: &Value,
    units: &[super::fingerprint::Fingerprint],
    target: &Value,
) -> Result<Value> {
    use std::io::Seek;
    let mut input = tempfile::tempfile()?;
    let units = units
        .iter()
        .map(|fp| (fp.unit.key(), fp))
        .collect::<std::collections::BTreeMap<_, _>>();
    serde_json::to_writer(
        &mut input,
        &json!({
            "plan":plan,"units":units,"staging":staging,"target":target
        }),
    )?;
    input.rewind()?;
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = capture(
        command(root, python)
            .args(["-I", "-B", "xtask/src/ci/environment_check.py"])
            .stdin(input),
    )?;
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_units_use_one_measured_snapshot() {
        let platform = &crate::ci::PLATFORMS[0];
        let mut report = json!({});
        let mut count = 0;
        for _ in 0..26 {
            once(platform, "sccache", false, &mut report, || {
                count += 1;
                Ok(json!({"format":1,"identity":{"platform":platform.name,
                    "pipeline":"sccache","stage":"worker"},"metrics":{"collections":1,"elapsed_us":17}}))
            }).unwrap();
        }
        assert_eq!(count, 1);
        let metrics = &report["environments"]["worker"]["metrics"];
        assert_eq!(metrics["collections"], 1);
        assert!(metrics["process_us"].is_u64());
        assert_eq!(metrics["elapsed_us"], 17);
        println!("{metrics}");
    }
}
