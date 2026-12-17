// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只让涉及界面绘制的改动触发指令数门槛。
use super::{Result, capture, command, plan::candidate::is_sha};
use serde_json::{Value, json};
use std::{env, fs, io::Write, path::Path};

fn relevant(path: &str) -> bool {
    path.starts_with("crates/cm-runtime/src/ui/")
        || path.starts_with("crates/cm-codex/src/ui/")
        || path.starts_with("examples/mods/translate/")
        || matches!(
            path,
            "crates/cm-codex/src/ui.rs"
                | "crates/cm-codex/src/model_io/ui.rs"
                | "crates/cm-codex/src/security.rs"
                | "crates/cm-runtime/benches/statusbar.rs"
                | "crates/codex-modloader/src/canvas.rs"
                | "crates/codex-modloader-abi/src/canvas.rs"
                | "xtask/src/ci/render.rs"
                | "upstream.toml"
                | "integration/codex/tests/statusbar.py"
        )
}

fn changed(root: &Path, base: &str) -> Result<bool> {
    if !is_sha(base) {
        return Err("界面基准需要完整的基准提交".into());
    }
    let diff = capture(command(root, "git").args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--name-only",
        "-z",
        base,
        "HEAD",
        "--",
    ]))?;
    for file in diff.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let path = std::str::from_utf8(file)?;
        if relevant(path) {
            return Ok(true);
        }
        if path.starts_with("integration/codex/patches/") && path.ends_with(".patch") {
            // 补丁删除或更名时也要检查旧内容。
            for revision in [base, "HEAD"] {
                let file = format!("{revision}:{path}");
                if command(root, "git")
                    .args(["cat-file", "-e", &file])
                    .output()?
                    .status
                    .success()
                {
                    let bytes =
                        capture(command(root, "git").args(["cat-file", "blob", &file]))?.stdout;
                    if String::from_utf8_lossy(&bytes).contains("codex-rs/tui/") {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

pub(super) fn plan(root: &Path, base: &str) -> Result {
    let run = changed(root, base)?;
    if let Some(path) = env::var_os("GITHUB_OUTPUT") {
        writeln!(fs::OpenOptions::new().append(true).open(path)?, "run={run}")?;
    }
    println!("run={run}");
    Ok(())
}

fn compare(report: &Value) -> Result<Value> {
    let count = |key: &str| report[key].as_u64().filter(|n| *n > 0).ok_or("指令数无效");
    let (base, slot) = (count("builtin")?, count("mod")?);
    if report["event"] != "Ir" || report["frames"] != 1 {
        return Err("预期单帧 Ir 计数".into());
    }
    Ok(
        json!({"limit_percent":5,"change_percent":100.0*(slot as f64/base as f64-1.0),
        "passed":u128::from(slot)*100<=u128::from(base)*105}),
    )
}

pub(super) fn run(root: &Path) -> Result {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err("基准只能在 Linux x64 运行".into());
    }
    let measured = capture(command(root, "cargo").args([
        "bench",
        "--locked",
        "-p",
        "cm-runtime",
        "--bench",
        "statusbar",
    ]))?;
    let mut result: Value = serde_json::from_slice(&measured.stdout)?;
    let head = capture(command(root, "git").args(["rev-parse", "HEAD"]))?;
    result["commit"] = std::str::from_utf8(&head.stdout)?.trim().into();
    result["comparison"] = compare(&result)?;
    let text = serde_json::to_string_pretty(&result)?;
    fs::write(root.join("target/statusbar-benchmark.json"), &text)?;
    println!("{text}");
    if result["comparison"]["passed"] != true {
        return Err("状态栏一帧指令数开销超过 5%".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_boundary_and_bad_samples() {
        let sample = |n| json!({"builtin":100,"mod":n,"event":"Ir","frames":1});
        assert_eq!(compare(&sample(105)).unwrap()["passed"], true);
        assert_eq!(compare(&sample(107)).unwrap()["passed"], false);
        assert!(compare(&sample(0)).is_err());
        assert!(compare(&json!({})).is_err());
    }
    #[test]
    fn interface_filter() {
        assert!(relevant("crates/cm-runtime/src/ui/canvas.rs"));
        assert!(relevant("crates/cm-codex/src/ui.rs"));
        assert!(!relevant("docs/author-guide.md"));
        assert!(!relevant("crates/cm-runtime/src/config.rs"));
    }
}
