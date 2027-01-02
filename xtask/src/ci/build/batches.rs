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

// 只试省 libtest 外壳。作者集成测试仍从同一份 main.rs 编出独立的非测试程序。
pub(super) const EMPTY: &str = "test-cargo-cm-bin-cargo-cm";

pub(super) fn can_omit(units: &[Fingerprint], full: &super::programs::Programs) -> bool {
    full.len() == units.len()
        && full.contains_key(EMPTY)
        && full.contains_key("test-cargo-cm-test-author")
        && full.contains_key("aux-cargo-cm")
        && units.iter().all(|fp| {
            fp.unknown.is_empty()
                && fp.inputs
                    .get("triple")
                    .is_some_and(|v| v == "x86_64-unknown-linux-gnu")
                && fp.inputs.get("features").is_some_and(|v| v == "default")
                && full.get(&fp.unit.key()).is_some_and(|p| p.fingerprint == *fp)
        })
}

pub(super) fn plan<'a>(
    missing: &[&'a Fingerprint],
    total: usize,
) -> BTreeMap<String, Vec<&'a Fingerprint>> {
    debug_assert!(missing.len() <= total);
    let mut batches: BTreeMap<String, Vec<&Fingerprint>> = BTreeMap::new();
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
) -> Result<Command> {
    let first = selection.first().ok_or("无编译目标")?;
    let mut cmd = recipe::tests(root, platform, mode, first)?;
    additional_targets(&mut cmd, selection)?;
    Ok(cmd)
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
        let settings = test(0);
        let mut other = test(1);
        other.unit = Unit::Test {
            package: "xtask".into(),
            kind_name: "bin".into(),
            target: "xtask".into(),
        };
        other.dir = "xtask".into();
        other.inputs.insert("unit".into(), other.unit.key());
        let full = plan(&[&settings, &other], 2);
        assert_eq!(full.len(), 2);
        for fp in [&settings, &other] {
            let key = fp.unit.key();
            assert_eq!(full[&key], plan(&[fp], 2)[&key]);
        }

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
