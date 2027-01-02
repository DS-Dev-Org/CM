// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只在验证分支用隔离的可执行文件驱动固定检出。正式计划没有这个选择分支。
use super::{Cache, Platform, Result, batches, capture, command, programs, save_report, tools};
use crate::ci::fingerprint::{self, Unit, hash_file};
use serde_json::{Value, json};
use std::{env, fs, path::Path};

// 主仓 53332716001/1 两端完整发现。Linux 逐条对齐标准冷验收 52189666045/1。
const SOURCE: &str = "c2814a93527add2a45bce8b3f07f26730bffe93e";
const SELECTION: &str =
    "5e56c12ec393c470b28ce6ec48717a878eaf90ed0f773cb72626654ed6825552";
const NEXTEST: &str =
    "48b24b85406132894d2fe89d25fd8397e92afe3027ded337ca99f09f92c783d5";

fn baseline(root: &Path) -> Result<programs::Programs> {
    let dir = root.join("../full");
    let report: Value = serde_json::from_slice(&fs::read(dir.join("cache-report.json"))?)?;
    let raw = fs::read(dir.join("ci-programs.json"))?;
    let test = &report["rust_tests"][0];
    let cli = "cargo-cm::bin/cargo-cm";
    let targets = test["targets"].as_array().ok_or("缺少完整发现")?;
    if report["source"] != SOURCE
        || report["manifest_sha256"] != fingerprint::sha(&raw)
        || report["tests"] != "passed"
        || test["list_exit"] != 0
        || test["exit"] != 0
        || test["starts"] != 1
        || test["retries"] != 0
        || test["inputs"]["nextest"] != NEXTEST
        || test["config_sha256"] != hash_file(&root.join(".config/nextest.toml"))?
        || fingerprint::sha(&serde_json::to_vec(&test["selection"])?) != SELECTION
        || targets
            != report["nextest_inputs"]["targets"]
                .as_array()
                .ok_or("缺少目标")?
        || !targets.iter().any(|t| t == cli)
        || test["selection"]
            .as_array()
            .ok_or("缺少用例")?
            .iter()
            .any(|t| t[0] == cli)
    {
        return Err("完整基线不符".into());
    }
    Ok(serde_json::from_slice(&raw)?)
}

pub(super) fn run(platform: &Platform, action: &str) -> Result {
    if platform.name != "linux-x64"
        || env::var("GITHUB_REPOSITORY")? != "DS-Dev-Org/CM-build-linux-x64"
        || env::var("GITHUB_REF")? != "refs/heads/validation/m1-15-precompile-audit"
        || env::var_os("CM_PLAN").is_some()
    {
        return Err("仅限独立只读对照".into());
    }
    let root = &env::current_dir()?;
    if action == "verify" {
        let raw = fs::read(root.join(super::REPORT))?;
        return programs::run(root, platform, &mut serde_json::from_slice(&raw)?);
    }
    if !matches!(action, "full" | "trial") {
        return Err("未登记的实验".into());
    }
    let rev = capture(command(root, "git").args(["rev-parse", "HEAD"]))?;
    let source = std::str::from_utf8(&rev.stdout)?.trim();
    let status = capture(command(root, "git").args(["status", "--porcelain"]))?;
    let mut units = fingerprint::inventory(root, platform, "none", None)?;
    units.retain(|fp| !matches!(fp.unit, Unit::Host));
    let omit = action == "trial"
        && source == SOURCE
        && status.stdout.is_empty()
        && hash_file(&tools::nextest(root))? == NEXTEST
        && baseline(root).is_ok_and(|full| batches::can_omit(&units, &full));
    if omit {
        units.retain(|fp| fp.unit.key() != batches::EMPTY);
    }
    let mut report = json!({"source":source, "workspace_only":true, "omit":omit});
    programs::assemble(
        root,
        root,
        platform,
        Cache::None,
        &mut report,
        &units,
        Default::default(),
    )?;
    save_report(root, &report)?;
    let result = programs::run(root, platform, &mut report);
    report["tests"] = json!(if result.is_ok() { "passed" } else { "failed" });
    save_report(root, &report)?;
    result
}
