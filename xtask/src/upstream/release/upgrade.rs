// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 核对锁定发行入口的结构。报告取值仍来自上游，不能用这些预期补齐缺项。
use super::{CONFIG, RELEASE, Result, between};
use serde_json::{Value, json};

pub(super) fn matrix<'a>(path: &str, workflow: &'a str) -> Result<Vec<&'a str>> {
    let required: &[&str] = if path == RELEASE {
        &[
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-musl",
        ]
    } else {
        &["x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"]
    };
    let rows = between(workflow, "\n        target:\n", "\n        bundle:")
        .map_err(|_| format!("{path} 缺少发行目标矩阵"))?;
    let mut targets = Vec::new();
    for (index, row) in rows.lines().enumerate() {
        let item = index + 1;
        let name = row
            .trim()
            .strip_prefix("- ")
            .ok_or_else(|| format!("{path} 发行矩阵第 {item} 项格式无效"))?;
        if targets.contains(&name) {
            return Err(format!("{path} 发行矩阵第 {item} 项目标重复").into());
        }
        targets.push(name);
    }
    for name in required {
        if !targets.contains(name) {
            return Err(format!("{path} 发行矩阵缺少目标 {name}").into());
        }
    }
    if let Some(index) = targets.iter().position(|name| !required.contains(name)) {
        let item = index + 1;
        return Err(format!("{path} 发行矩阵第 {item} 项目标未经核对").into());
    }
    Ok(targets)
}

pub(super) fn primary(target: &str, names: &str) -> bool {
    let binaries = [
        "codex",
        "codex-code-mode-host",
        "codex-exec-server",
        "codex-responses-api-proxy",
    ];
    let helper = target.ends_with("-unknown-linux-musl").then_some("bwrap");
    names
        .split_ascii_whitespace()
        .eq(binaries.into_iter().chain(helper))
}

pub(super) fn command<'a>(path: &str, workflow: &'a str) -> Result<&'a str> {
    let init = "build_args=()";
    let append = r#"build_args+=(--bin "$binary")"#;
    let script = workflow.lines().map(str::trim);
    let mut lines = script
        .clone()
        .filter(|s| s.starts_with("build_args") || s.contains("build_args[@]"));
    if lines.next() != Some(init) || lines.next() != Some(append) {
        return Err(format!("{path} 未识别的 Cargo build_args 参数").into());
    }
    if path == RELEASE {
        let expected = [
            init,
            "for binary in ${{ matrix.binaries }}; do",
            r#"if [[ "$binary" == "bwrap" ]]; then"#,
            "continue",
            "fi",
            append,
            "done",
        ];
        let body = script
            .skip_while(|s| *s != init)
            .filter(|s| !s.is_empty() && !s.starts_with('#'));
        if !body.take(expected.len()).eq(expected) {
            return Err(format!("{path} 无法确认主命令跳过单独构建的 bwrap").into());
        }
    }
    let Some(command) = lines.next() else {
        return Err(format!("{path} 缺少 Cargo 发行命令").into());
    };
    if command != r#"cargo build --target "$target" --release --timings "${build_args[@]}""#
        || lines.next().is_some()
    {
        return Err(format!("{path} 未识别的 Cargo 发行命令或参数").into());
    }
    Ok(command)
}

pub(super) fn msvc(config: &Value, cfg: &str, target: &str) -> Result<()> {
    let flags = |arg: &str| json!(["-C", "link-arg=/STACK:8388608", "-C", arg]);
    let common = flags("target-feature=+crt-static");
    let specific = if target == "aarch64-pc-windows-msvc" {
        flags("link-arg=/arm64hazardfree")
    } else {
        Value::Null
    };
    for (key, flags) in [(cfg, common), (target, specific)] {
        let table = &config["target"][key];
        if table["rustflags"] != flags || !table["linker"].is_null() {
            return Err(format!("{CONFIG} {key} 的 rustflags 或 linker 未经核对").into());
        }
    }
    Ok(())
}

pub(super) fn musl(
    target: &str,
    script: &str,
    compiler: &str,
    fallback: &str,
    flags: &[&str],
) -> Result<()> {
    // 同时检查探测、赋值和交给 Cargo 的值。仅探测 GCC 不能证明脚本选中了它。
    let lines = script
        .lines()
        .map(str::trim)
        .filter(|s| !s.starts_with('#'));
    let drivers = lines.clone().filter(|s| {
        s.contains("musl_linker=")
            || s.contains("zig_bin=")
            || s.contains("cargo_linker_var")
            || s.contains("_LINKER=")
    });
    if compiler != target.replace("-unknown-linux-musl", "-linux-musl-gcc")
        || fallback != "musl-gcc"
        || !drivers.eq([
            r#"musl_linker="$(command -v "${arch}-linux-musl-gcc")""#,
            r#"musl_linker="$(command -v musl-gcc)""#,
            r#"zig_bin="$(command -v zig)""#,
            r#"cargo_linker_var="CARGO_TARGET_${TARGET^^}_LINKER""#,
            r#"cargo_linker_var="${cargo_linker_var//-/_}""#,
            r#"echo "${cargo_linker_var}=${musl_linker}" >> "$GITHUB_ENV""#,
        ])
    {
        return Err("musl_linker 工具或导出变化，核对 musl GCC 候选和 Zig 包装器".into());
    }
    let expected: &[&str] = if target == "x86_64-unknown-linux-musl" {
        &[
            "-Cllvm-args=--addrsig",
            "-Clink-arg=-fuse-ld=lld",
            "-Clink-arg=-Wl,--icf=safe,-z,pack-relative-relocs",
        ]
    } else {
        &[]
    };
    let export = r#"echo "RUSTFLAGS=${RUSTFLAGS:+$RUSTFLAGS }${link_flags[*]}" >> "$GITHUB_ENV""#;
    let mut writes = lines.filter(|s| s.starts_with("link_flags") || s.contains("RUSTFLAGS"));
    let assignment = writes.next().unwrap_or_default();
    if flags != expected
        || !assignment.starts_with("link_flags=(")
        || !assignment.ends_with(')')
        || !writes.eq([export])
    {
        return Err("link_flags 含未核对的参数或链接后端变化".into());
    }
    Ok(())
}
