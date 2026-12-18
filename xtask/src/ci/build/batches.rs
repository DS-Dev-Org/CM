// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只批量表达同一包内的精确集成测试选择。仍由各个程序的原始清单核验生成物。
use super::{Cache, Platform, Result, recipe};
use crate::ci::fingerprint::{Fingerprint, Unit};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

fn same_inputs(a: &Fingerprint, b: &Fingerprint) -> bool {
    fn options(fp: &Fingerprint) -> impl Iterator<Item = (&String, &String)> {
        fp.inputs
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "unit" | "owner") && !k.starts_with("embedded/"))
    }
    a.version == b.version
        && a.unknown.is_empty()
        && b.unknown.is_empty()
        && options(a).eq(options(b))
}

fn single_package(a: &Fingerprint, b: &Fingerprint) -> bool {
    matches!((&a.unit, &b.unit),
        (Unit::Test{package:p,kind_name:k,..}, Unit::Test{package:q,kind_name:l,..})
        if p==q && k=="test" && l=="test")
        && a.dir == b.dir
        && same_inputs(a, b)
}

pub(super) fn plan<'a>(
    missing: &[&'a Fingerprint],
    total: usize,
) -> BTreeMap<String, Vec<&'a Fingerprint>> {
    let mut batches = BTreeMap::new();
    let Some(first) = missing.first() else {
        return batches;
    };
    if missing.len() == total
        && first.inputs.get("features").is_some_and(|v| v == "default")
        && missing.iter().all(|fp| same_inputs(first, fp))
    {
        batches.insert(first.unit.key(), missing.to_vec());
        return batches;
    }
    for &fp in missing {
        if let Some(batch) = batches.values_mut().find(|v| single_package(v[0], fp)) {
            batch.push(fp);
        } else {
            batches.insert(fp.unit.key(), vec![fp]);
        }
    }
    batches
}

fn additional_targets(cmd: &mut Command, selection: &[&Fingerprint]) -> Result {
    let first = selection[0];
    for fp in &selection[1..] {
        if !single_package(first, fp) {
            return Err("不能合批的测试选择".into());
        }
        if let Unit::Test { target, .. } = &fp.unit {
            cmd.args(["--test", target]);
        }
    }
    if let Some(features) = first
        .inputs
        .get("features")
        .filter(|v| v.as_str() != "default")
    {
        cmd.args(["--features", features]);
    }
    Ok(())
}

pub(super) fn command(
    root: &Path,
    platform: &Platform,
    mode: Cache,
    selection: &[&Fingerprint],
    cargo: &serde_json::Value,
) -> Result<Command> {
    let first = selection.first().ok_or("无编译目标")?;
    if selection.len() == 1 || selection.iter().all(|fp| single_package(first, fp)) {
        let mut cmd = recipe::tests(root, platform, mode, &selection[..1])?;
        additional_targets(&mut cmd, selection)?;
        return Ok(cmd);
    }
    if first.inputs.get("features").is_none_or(|f| f != "default")
        || !selection.iter().all(|fp| same_inputs(first, fp))
    {
        return Err("工作区编译输入不一致".into());
    }
    // 仅在所选身份与 Cargo 工作区完全相同时才允许展开 --workspace。
    let mut keys = std::collections::BTreeSet::new();
    for package in cargo["packages"].as_array().ok_or("缺少包清单")? {
        for target in package["targets"].as_array().ok_or("缺少目标清单")? {
            if target["test"] == true {
                keys.insert(
                    Unit::Test {
                        package: package["name"].as_str().ok_or("缺少包名")?.into(),
                        target: target["name"].as_str().ok_or("缺少目标名")?.into(),
                        kind_name: target["kind"][0].as_str().ok_or("缺少目标类型")?.into(),
                    }
                    .key(),
                );
            }
        }
    }
    if keys.len() != selection.len() || !selection.iter().all(|fp| keys.remove(&fp.unit.key())) {
        return Err("局部缺口不能按整个工作区编译".into());
    }
    recipe::tests(root, platform, mode, selection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn test(index: usize) -> Fingerprint {
        let unit = Unit::Test {
            package: "sample".into(),
            kind_name: "test".into(),
            target: format!("case{index}"),
        };
        Fingerprint {
            version: 2,
            digest: format!("{index:064x}"),
            dir: "crates/sample".into(),
            files: BTreeMap::new(),
            inputs: BTreeMap::from([
                ("unit".into(), unit.key()),
                ("features".into(), "default".into()),
                ("profile".into(), "test".into()),
                ("triple".into(), "x86_64-unknown-linux-gnu".into()),
            ]),
            unit,
            unknown: BTreeSet::new(),
        }
    }

    #[test]
    fn twenty_targets_eight_gaps_one_request_preserves_individual_units() {
        let units: Vec<_> = (0..20).map(test).collect();
        let missing: Vec<_> = units.iter().step_by(2).take(8).collect();
        let batches = plan(&missing, 20);
        assert_eq!(batches.len(), 1);
        let batch = &batches[&missing[0].unit.key()];
        assert_eq!(batch, &missing);
        let mut cmd = Command::new("cargo");
        cmd.args(["-p", "sample", "--test", "case0"]);
        additional_targets(&mut cmd, batch).unwrap();
        let args: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(args.iter().filter(|&&a| a == "--test").count(), 8);
        assert!(!args.contains(&"--workspace"));
        for i in 0..20 {
            assert_eq!(
                args.contains(&format!("case{i}").as_str()),
                i < 16 && i % 2 == 0
            );
        }
        assert_eq!(
            plan(&units.iter().collect::<Vec<_>>(), 20)
                .values()
                .next()
                .unwrap()
                .len(),
            20
        );
        assert!(plan(&[], 20).is_empty());
    }

    #[test]
    fn mixed_settings_and_uncertain_inputs_do_not_expand_partial_requests() {
        let mut units: Vec<_> = (0..8).map(test).collect();
        for (i, k) in [
            (1, "features"),
            (3, "features"),
            (4, "profile"),
            (5, "triple"),
        ] {
            units[i].inputs.insert(k.into(), "alternate".into());
        }
        units[6].unknown.insert("recipe".into());
        units[7].dir = "elsewhere".into();
        let selected = units.iter().collect::<Vec<_>>();
        let batches = plan(&selected, 8);
        assert_eq!(batches.len(), 6);
        let mut cmd = Command::new("cargo");
        additional_targets(&mut cmd, &batches[&units[1].unit.key()]).unwrap();
        assert!(cmd.get_args().any(|v| v == "alternate"));
        assert!(additional_targets(&mut cmd, &selected).is_err());
    }
}
