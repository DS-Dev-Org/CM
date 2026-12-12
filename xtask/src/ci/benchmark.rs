// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::{Result, capture, command};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn compare(current: &Value, baseline: &Value) -> Result<Value> {
    let mut change = json!({});
    for key in ["load_ns", "round_trip_ns"] {
        let value = current[key]
            .as_u64()
            .filter(|&v| v != 0)
            .ok_or("基准测量值无效")?;
        let previous = baseline[key]
            .as_u64()
            .filter(|&v| v != 0)
            .ok_or("基线测量值无效")?;
        change[key] = json!(100.0 * (value as f64 / previous as f64 - 1.0));
    }
    Ok(change)
}

pub(super) fn run(root: &Path) -> Result {
    let bench = capture(command(root, "cargo").args([
        "bench",
        "--locked",
        "-p",
        "cm-runtime",
        "--bench",
        "runtime",
    ]))?;
    let mut current: Value = serde_json::from_slice(&bench.stdout)?;
    let sha = capture(command(root, "git").args(["rev-parse", "HEAD"]))?;
    current["commit"] = std::str::from_utf8(&sha.stdout)?.trim().into();
    let path = root.join("benchmarks/runtime-linux-x64.json");
    let mut report = json!({"current":current});
    if path.exists() {
        let baseline: Value = serde_json::from_slice(&fs::read(path)?)?;
        report["change_percent"] = compare(&report["current"], &baseline)?;
        report["baseline"] = baseline;
    }
    let bytes = serde_json::to_vec_pretty(&report)?;
    fs::write(root.join("target/runtime-benchmark.json"), &bytes)?;
    println!("{}", std::str::from_utf8(&bytes)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_like_metrics_and_rejects_an_empty_baseline() {
        let before = json!({"load_ns":100, "round_trip_ns":200});
        let after = json!({"load_ns":125, "round_trip_ns":100});
        assert_eq!(
            compare(&after, &before).unwrap(),
            json!({"load_ns":25.0, "round_trip_ns":-50.0})
        );
        assert!(compare(&after, &json!({})).is_err());
    }
}
