// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只关联本次命令生成的 Cargo 时间线，原始 HTML 不进入 CI 工件。
use super::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) struct Capture {
    directory: PathBuf,
    before: BTreeSet<PathBuf>,
}

fn reports(directory: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut found = BTreeSet::new();
    if directory.try_exists()? {
        for item in fs::read_dir(directory)? {
            let entry = item?;
            let file = entry.file_name();
            let name = file.to_string_lossy();
            if name.starts_with("cargo-timing-")
                && name.ends_with(".html")
                && entry.file_type()?.is_file()
            {
                found.insert(entry.path());
            }
        }
    }
    Ok(found)
}

impl Capture {
    pub(super) fn start(cmd: &mut Command) -> Option<Self> {
        if !matches!(cmd.get_program().to_str(), Some("cargo" | "mbx"))
            || std::env::var("CM_CI_METRICS").as_deref() == Ok("off")
        {
            return None;
        }
        let directory = Path::new(
            cmd.get_envs()
                .find(|(k, _)| *k == OsStr::new("CARGO_TARGET_DIR"))?
                .1?,
        )
        .join("cargo-timings");
        let before = reports(&directory).ok()?;
        if !cmd.get_args().any(|arg| arg == "--timings") {
            cmd.arg("--timings");
        }
        Some(Self { directory, before })
    }

    pub(super) fn finish(self, root: &Path, index: usize, requests: &Value) -> Result<Value> {
        let after = reports(&self.directory)?;
        let mut files = after.difference(&self.before);
        let file = files.next().ok_or("未取得本次 Cargo 时间线")?;
        if files.next().is_some() || file.metadata()?.len() > 32 << 20 {
            return Err("Cargo 时间线不唯一或过大".into());
        }
        let summary = extract(&fs::read_to_string(file)?)?;
        let target = root.join("target/ci-timings");
        fs::create_dir_all(&target)?;
        let output = serde_json::to_vec(&summary)?;
        let name = format!("compile-{}.json", index + 1);
        fs::write(target.join(&name), &output)?;
        Ok(
            json!({"file":name, "bytes":output.len(), "units":summary.len(),
                  "profile":profile(&summary, &requests["proc_macros"]),
                  "sha256":crate::ci::fingerprint::sha(&output)}),
        )
    }
}

// 报告保留有限的聚合值。依赖编号、调用顺序及起止时间只在短期时间线中。
fn profile(units: &[Value], macros: &Value) -> Value {
    let mut versions = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut totals = BTreeMap::<(&str, &str, &str, Vec<&str>), u64>::new();
    for row in units {
        let name = row["name"].as_str().unwrap();
        let version = row["version"].as_str().unwrap();
        versions.entry(name).or_default().insert(version);
        let features = row["features"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let key = (name, version, row["kind"].as_str().unwrap(), features);
        *totals.entry(key).or_default() += row["duration_ms"].as_u64().unwrap();
    }
    let mut variants = BTreeMap::<_, usize>::new();
    for (name, version, kind, _) in totals.keys() {
        *variants.entry((*name, *version, *kind)).or_default() += 1;
    }
    let mut groups = totals.into_iter().collect::<Vec<_>>();
    groups.sort_by_key(|(_, time)| std::cmp::Reverse(*time));
    let mut selected = Vec::new();
    let mut bytes = 0;
    let mut omitted = 0;
    for (i, ((name, version, kind, features), duration)) in groups.into_iter().enumerate() {
        let duplicate = versions[name].len() > 1;
        let is_macro = kind == "other"
            && macros
                .as_array()
                .is_some_and(|a| a.iter().any(|n| n == name));
        if i >= 8 && !is_macro && !duplicate && variants[&(name, version, kind)] == 1 {
            continue;
        }
        let row = json!({"name":name,"version":version,"kind":kind,"features":features,
                         "unit_ms":duration,"duplicate":duplicate,"proc_macro_request":is_macro});
        let size = row.to_string().len();
        if bytes + size <= 16384 {
            selected.push(row);
            bytes += size;
        } else {
            omitted += 1;
        }
    }
    json!({"groups":selected, "over_budget":omitted,
           "positive_units":units.iter().filter(|r| r["duration_ms"] != 0).count()})
}

fn extract(html: &str) -> Result<Vec<Value>> {
    let (_, raw) = html
        .split_once("const UNIT_DATA = ")
        .ok_or("缺少 Cargo 单元数据")?;
    let units = Vec::<Value>::deserialize(&mut serde_json::Deserializer::from_str(raw))?;
    let mut selected = Vec::new();
    for item in units {
        // 仅保留 crate 名称、版本、feature、无路径的目标类型和时间、依赖编号。
        let mut row = json!({});
        let target = item["target"].as_str().unwrap_or_default();
        row["kind"] = json!(if target.contains("build-script") {
            "build-script"
        } else if target.contains("(test)") {
            "test"
        } else if target.contains("bin") {
            "binary"
        } else {
            "other"
        });
        for key in ["name", "version"] {
            let text = item[key].as_str().ok_or("缺少 crate 字段")?;
            if text.is_empty()
                || !text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
            {
                return Err("非法 crate 字段".into());
            }
            row[key] = json!(text);
        }
        for key in ["start", "duration"] {
            let value = item[key]
                .as_f64()
                .filter(|v| (0.0..86400.0).contains(v))
                .ok_or("单元时长无效")?;
            row[format!("{key}_ms")] = json!((value * 1000.0).round() as u64);
        }
        let features = item["features"].as_array().ok_or("缺少特性")?;
        if !features.iter().all(|v| {
            v.as_str().is_some_and(|s| {
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
            })
        }) {
            return Err("非法特性".into());
        }
        row["features"] = json!(features);
        for section in item["sections"].as_array().into_iter().flatten() {
            if let Some(name @ ("frontend" | "codegen" | "link")) = section[0].as_str()
                && let (Some(a), Some(b)) =
                    (section[1]["start"].as_f64(), section[1]["end"].as_f64())
                && (0.0..86400.0).contains(&(b - a))
            {
                row[format!("{name}_ms")] = json!(((b - a) * 1000.0).round() as u64);
            }
        }
        row["i"] = json!(item["i"].as_u64().ok_or("缺少编号")?);
        for key in ["unblocked_units", "unblocked_rmeta_units"] {
            row[key] = json!(serde_json::from_value::<Vec<usize>>(item[key].clone())?);
        }
        selected.push(row);
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_old_charts_and_never_evaluates_script_or_copies_paths() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("cargo-timings");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("cargo-timing-old.html"), "old").unwrap();
        let probe = || Capture {
            directory: target.clone(),
            before: reports(&target).unwrap(),
        };
        assert!(probe().finish(root.path(), 0, &Value::Null).is_err());
        let capture = probe();
        let unit = json!({"i":1,"name":"syn","version":"2.0.119","start":0.2,"duration":2.125,
            "target":"secret-path","features":["full"],"unblocked_units":[2],"unblocked_rmeta_units":[]});
        let html = format!("<script>const UNIT_DATA = [{unit}];throw 1;</script>");
        fs::write(target.join("cargo-timing-current.html"), &html).unwrap();
        let result = capture.finish(root.path(), 0, &Value::Null).unwrap();
        assert_eq!(result["units"], 1);
        assert_eq!(result["profile"]["groups"][0]["unit_ms"], 2125);
        assert_eq!(result["profile"]["positive_units"], 1);
        let file =
            fs::read_to_string(root.path().join("target/ci-timings/compile-1.json")).unwrap();
        assert!(!file.contains("secret-path"));
        assert_eq!(
            serde_json::from_str::<Value>(&file).unwrap()[0]["duration_ms"],
            2125
        );
        assert!(extract(&html.replace("full", "../token")).is_err());
    }

    #[test]
    fn profiles_separate_features_versions_and_macro_requests() {
        let unit = |name, version, feature, ms| {
            json!({"name":name, "version":version,
            "kind":"other","duration_ms":ms, "features":[feature],"start_ms":456})
        };
        let rows = [
            unit("a", "1", "x", 23),
            unit("a", "1", "y", 34),
            unit("a", "2", "x", 0),
            unit("a", "1", "x", 20),
            unit("macro", "1", "x", 10),
        ];
        let table = profile(&rows, &json!(["macro"]));
        let groups = table["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0]["unit_ms"], 43);
        assert_eq!(groups.iter().filter(|g| g["duplicate"] == true).count(), 3);
        assert_eq!(groups[2]["proc_macro_request"], true);
        assert_eq!(table["positive_units"], 4);
        assert!(!table.to_string().contains("start_ms"));
    }
}
