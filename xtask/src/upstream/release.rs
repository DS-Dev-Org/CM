// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::{Pin, Result, git};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

const TOOLCHAIN: &str = "codex-rs/rust-toolchain.toml";
const MANIFEST: &str = "codex-rs/Cargo.toml";
const CONFIG: &str = "codex-rs/.cargo/config.toml";
const RELEASE: &str = ".github/workflows/rust-release.yml";
const WINDOWS: &str = ".github/workflows/rust-release-windows.yml";
const MUSL: &str = ".github/scripts/install-musl-build-tools.sh";

fn read(repo: &Path, rev: &str, path: &str) -> Result<String> {
    let bytes = git(repo, ["show", &format!("{rev}:{path}")])?;
    Ok(String::from_utf8(bytes)?)
}

fn profile(manifest: &str) -> Result<Value> {
    let mut file: Value = toml::from_str(manifest)?;
    let release = file
        .pointer_mut("/profile/release")
        .ok_or("缺少 profile.release")?
        .take();
    for key in ["lto", "debug", "strip", "codegen-units", "split-debuginfo"] {
        if release[key].is_null() {
            return Err(format!("{MANIFEST} 缺少 profile.release.{key}").into());
        }
    }
    Ok(release)
}

fn differences(before: &Value, after: &Value) -> Vec<Value> {
    let keys = [before, after]
        .into_iter()
        .flat_map(|v| v.as_object().unwrap().keys())
        .collect::<BTreeSet<_>>();
    keys.into_iter()
        .filter(|key| before[*key] != after[*key])
        .map(|key| {
            json!({
                "source": MANIFEST, "field": format!("profile.release.{key}"),
                "pinned": before[key], "patched": after[key]
            })
        })
        .collect()
}

// shortcut: 只解析锁定脚本的固定片段，上游升级时复核条件与命令，不执行脚本。
fn between<'a>(text: &'a str, start: &str, end: &str) -> Result<&'a str> {
    text.split_once(start)
        .and_then(|(_, rest)| rest.split_once(end))
        .map(|(value, _)| value)
        .ok_or_else(|| format!("未识别的发行输入 {start} … {end}").into())
}

fn linux(target: &str, workflow: &str, script: &str) -> Result<Value> {
    let arch = between(script, &format!("{target})\n    arch=\""), "\"")?;
    let pattern = between(script, "command -v \"", "\"")?;
    let compiler = pattern.replace("${arch}", arch);
    let fallback = between(script, "elif command -v ", " ")?;
    let switch = between(workflow, "CODEX_MUSL_RELEASE_LINK_FLAGS: \"", "\"")?;
    let test = "\"${CODEX_MUSL_RELEASE_LINK_FLAGS:-}\" == \"";
    let condition = script
        .lines()
        .find(|line| line.starts_with("if [[ ") && line.contains(test))
        .ok_or("缺少发行链接条件")?;
    let arch_target = between(condition, "\"${TARGET}\" == \"", "\"")?;
    let required = between(condition, test, "\"")?;
    let flags = if target == arch_target && switch == required {
        between(script, "link_flags=(", ")")?
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut cflags = between(script, "cflags=\"", "\"")?.to_owned();
    let mut cxxflags = between(script, "cxxflags=\"", "\"")?.to_owned();
    let c_target = between(script, "if [[ \"${TARGET}\" == \"", "\" ]]; then")?;
    if target == c_target {
        cflags.push_str(between(script, "cflags=\"${cflags}", "\"")?);
        cxxflags.push_str(between(script, "cxxflags=\"${cxxflags}", "\"")?);
    }
    Ok(json!({
        "source": MUSL, "linker_candidates": [compiler, fallback],
        "CODEX_MUSL_RELEASE_LINK_FLAGS": switch, "rustflags": flags,
        "CFLAGS": cflags, "CXXFLAGS": cxxflags,
    }))
}

fn platform(target: &str, workflow: &str, config: &Value, script: &str) -> Result<Value> {
    if target.ends_with("-pc-windows-msvc") {
        let cfg = r#"cfg(all(windows, target_env = "msvc"))"#;
        let common = config["target"][cfg]["rustflags"]
            .as_array()
            .ok_or("MSVC 缺少通用 rustflags")?;
        let specific = &config["target"][target]["rustflags"];
        let key = format!("CFLAGS_{}", target.replace('-', "_"));
        let cflags = config["env"][key].as_str().ok_or("MSVC 缺少 CFLAGS")?;
        let sqlite = between(workflow, "if [[ \"$target\" == \"", "\"")?;
        let mut windows = json!({
            "source": CONFIG, "cfg_rustflags": common,
            "target_rustflags": specific, "CFLAGS": cflags
        });
        if target == sqlite {
            let flag = between(workflow, "export LIBSQLITE3_FLAGS=", "\n")?;
            windows["LIBSQLITE3_FLAGS"] = flag.into();
        }
        Ok(windows)
    } else if target.ends_with("-unknown-linux-musl") {
        linux(target, workflow, script).map_err(|e| format!("{MUSL} {e}").into())
    } else if target.ends_with("-apple-darwin") {
        Ok(json!({}))
    } else {
        Err(format!("未识别的发行目标 {target}").into())
    }
}

pub(super) fn report(repo: &Path, pin: &Pin) -> Result<Value> {
    let source = |path| read(repo, &pin.commit, path);
    let toolchain: Value = toml::from_str(&source(TOOLCHAIN)?)?;
    let channel = toolchain["toolchain"]["channel"]
        .as_str()
        .ok_or("缺少上游 Rust 版本")?;
    let config: Value = toml::from_str(&source(CONFIG)?)?;
    let script = source(MUSL)?;
    let release = profile(&source(MANIFEST)?)?;
    let head = super::revision(repo, "HEAD")?.ok_or("缺少补丁后提交")?;
    let patched = profile(&read(repo, &head, MANIFEST)?)?;
    let diff = differences(&release, &patched);
    let mut targets = json!({});
    for path in [RELEASE, WINDOWS] {
        let workflow = source(path)?;
        let matrix = between(&workflow, "\n        target:\n", "\n        bundle:")?;
        let stable = between(&workflow, "STABLE_GIT_COMMIT=\"", "\"")?;
        let bins = "\"${build_args[@]}\"";
        let command = workflow
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("cargo build ") && line.contains(bins))
            .ok_or_else(|| format!("{path} 缺少 Cargo 发行命令"))?;
        for row in matrix.lines() {
            let target = row.trim().strip_prefix("- ").ok_or("目标格式无效")?;
            if !targets[target].is_null() {
                return Err(format!("{path} 重复目标 {target}").into());
            }
            let mut effective = release.clone();
            if path == RELEASE {
                let expr = between(&workflow, "CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO: ", "\n")?;
                let os = between(expr, "contains(matrix.target, '", "')")?;
                let choice = if target.contains(os) { "&& '" } else { "|| '" };
                effective["split-debuginfo"] = between(expr, choice, "'")?.into();
            }
            let options = platform(target, &workflow, &config, &script)
                .map_err(|e| format!("{path} {target} {e}"))?;
            let bundle = format!("target: {target}\n            bundle: primary");
            let start = workflow.find(&bundle).ok_or("缺少 primary 发行包")?;
            let section = workflow[start..].split("\n          - ").next().unwrap();
            let args = between(section, "binaries: \"", "\"")?
                .split_ascii_whitespace()
                .filter(|bin| *bin != "bwrap")
                .map(|bin| format!("--bin {bin}"))
                .collect::<Vec<_>>()
                .join(" ");
            let cargo = command.replace("\"$target\"", target);
            targets[target] = json!({
                "workflow": path, "STABLE_GIT_COMMIT": stable,
                "command": cargo.replace(bins, &args),
                "profile": effective, "platform": options,
                "split_debuginfo_source": if path == RELEASE { path } else { MANIFEST },
            });
        }
    }
    if targets.as_object().unwrap().len() != 6 {
        return Err("上游发行目标数量不符".into());
    }
    Ok(json!({
        "tag": pin.tag, "commit": pin.commit, "patched_commit": head,
        "toolchain": { "source": TOOLCHAIN, "channel": channel },
        "manifest": MANIFEST, "config": CONFIG, "release": release, "targets": targets,
        "JEMALLOC_SYS_WITH_MALLOC_CONF": config["env"]["JEMALLOC_SYS_WITH_MALLOC_CONF"],
        "profile_diff": diff
    }))
}

pub(super) fn check(repo: &Path, pin: &Pin) -> Result<()> {
    let report = report(repo, pin)?;
    println!("{report}");
    if report["profile_diff"] != json!([]) {
        return Err(format!("补丁改变发行配置 {}", report["profile_diff"]).into());
    }
    Ok(())
}
