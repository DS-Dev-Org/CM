// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 手动验证限定在只读的 Linux x64 重编。采样缺口不改变编译结果。
use super::super::artifacts::Index;
use crate::ci::plan::candidate::is_sha;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

fn selected(plan: &Value, report: &Value) -> bool {
    plan["schema"] == 2
        && plan["purpose"] == "manual"
        && plan["worker"]["branch"] == "ci-test"
        && plan["worker"]["repository"] == "DS-Dev-Org/CM-build-linux-x64"
        && plan["cache"]["write"] == false
        && plan["source"]["repository"] == "DS-Dev-Org/CM"
        && report["sha"].as_str().is_some_and(is_sha)
        && plan["source"]["sha"] == report["sha"]
        && plan["platform"] == "linux-x64"
        && plan["pipeline"] == "standard"
        && plan["reuse"] == "rebuild"
        && plan["stages"] == json!(["setup", "compile", "report"])
        && plan["suites"] == json!([])
        && report["pipeline"] == "sccache"
        && report["platform"] == "linux-x64"
}

pub(super) fn enabled(report: &Value, index: usize) -> bool {
    let run = &report["compiler_runs"][index];
    if !cfg!(all(target_os = "linux", target_arch = "x86_64"))
        || run["host_command"]["program"] != "cargo"
        || run["host_command"]["rustup_channel"] != "1.99.1"
        || std::env::var("GITHUB_REF").as_deref() != Ok("refs/heads/ci-test")
        || std::env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_dispatch")
    {
        return false;
    }
    // Index 另核对实际工作流 SHA、仓库与只读入口。
    matches!(Index::from_env(), Ok(Some(i)) if selected(&i.plan, report))
}

fn digest(data: &Value) -> Option<&str> {
    let s = data.as_str()?;
    (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
}

fn version_part(part: &str) -> bool {
    !part.is_empty() && part.len() <= 5 && part.bytes().all(|b| b.is_ascii_digit())
}

fn evidence(sample: &Value) -> Option<Value> {
    let output = digest(&sample["output_sha256"])?;
    let mut link = json!({
        "status":"unverified","target":"x86_64-unknown-linux-gnu","output_sha256":output
    });
    for (role, names) in [
        ("rustc", &["rustc"][..]),
        ("driver", &["gcc", "clang"][..]),
        ("backend", &["rust-lld", "ld.bfd", "ld.lld", "ld"][..]),
    ] {
        let tool = &sample[role];
        let name = tool["name"].as_str()?;
        let version = tool["version"].as_str()?;
        let mut parts = version.split('.');
        if !names.contains(&name)
            || !(2..=4).contains(&parts.clone().count())
            || !parts.all(version_part)
            || (role == "rustc" && version != "1.99.1")
        {
            return None;
        }
        let sha = digest(&tool["sha256"])?;
        link[role] = json!({"name":name, "version":version, "sha256":sha});
    }
    for field in [
        "output_seen",
        "target_explicit",
        "opt_level_3",
        "codegen_units_4",
        "strip_symbols",
        "lto_off",
        "fuse_ld_lld",
        "icf_safe",
        "pack_relative_relocs",
    ] {
        link[field] = sample[field].as_bool()?.into();
    }
    Some(link)
}

pub(super) fn record(run: &mut Value, sample: &Value) {
    if let Some(n) = sample["samples"].as_u64() {
        run["link_observation"] = json!({
            "samples":n, "period_ms":250, "processes":sample["processes"].as_u64(),
            "observed_wall_ms":sample["observed_wall_ms"].as_f64()
        });
    }
    let valid = sample["samples"].as_u64().is_some_and(|n| n > 0)
        && sample["processes"].as_u64().is_some_and(|n| n > 0)
        && sample["period_ms"] == 250
        && sample["reason"].is_null();
    if let Some(link) = evidence(&sample["cm"]).filter(|_| valid) {
        run["host_link"] = link;
    } else {
        let reasons = ["missing", "ambiguous", "tool", "output", "arguments"];
        let reason = sample["reason"]
            .as_str()
            .filter(|s| reasons.contains(s))
            .unwrap_or("unavailable");
        run["host_link"] = json!({"status":"unverified","reason":reason});
    }
}

pub(in crate::ci::build) fn bind_host(report: &mut Value, sha: &str) {
    let runs = &mut report["compiler_runs"];
    let Some(run) = runs.as_array_mut().and_then(|r| r.last_mut()) else {
        return;
    };
    if !run["host_link"]["output_sha256"].is_string() {
        return;
    }
    if run["status"] == "passed"
        && run["units"] == json!(["host"])
        && run["host_link"]["output_sha256"] == sha
    {
        run["host_link"]["status"] = json!("observed");
    } else {
        run["host_link"] = json!({"status":"unverified","reason":"output"});
    }
}
