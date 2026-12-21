// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod upgrade;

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
    let source = format!("{rev}:{path}");
    let bytes = git(repo, ["show", &source]).map_err(|_| format!("{source} 缺少或无法读取"))?;
    String::from_utf8(bytes).map_err(|_| format!("{source} 不是 UTF-8").into())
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

fn exported<'a>(script: &'a str, variable: &str) -> Result<&'a str> {
    between(script, &format!("echo \"{variable}="), "\"")
}

fn assigned<'a>(script: &'a str, variable: &str) -> Result<&'a str> {
    let prefix = format!("{variable}=");
    script
        .lines()
        .find_map(|s| s.trim().strip_prefix(&prefix))
        .map(|s| s.trim_end_matches(" \\").trim_matches('"'))
        .ok_or_else(|| format!("缺少 {variable} 赋值").into())
}

fn env_name(script: &str, target: &str, variable: &str) -> Result<String> {
    if let Some(name) = variable.strip_prefix("${") {
        return Ok(assigned(script, name.trim_end_matches('}'))?
            .replace("${TARGET}", target)
            .replace('-', "_"));
    }
    Ok(variable.to_owned())
}

// 只保留脚本中包含指定赋值的顶层条件及其原文，不推断 runner 的文件或环境。
fn guarded<'a>(script: &'a str, marker: &str) -> Result<(&'a str, &'a str)> {
    script
        .split("\nif [[ ")
        .skip(1)
        .filter_map(|s| s.split_once("\nfi")?.0.split_once(" ]]; then"))
        .find(|(_, body)| body.contains(marker))
        .ok_or_else(|| format!("缺少 {marker} 的条件").into())
}

fn zig_includes(wrapper: &str) -> Result<Value> {
    let rules = wrapper
        .lines()
        .map(str::trim)
        .filter(|s| {
            s.contains("/usr/include")
                || s.starts_with("args+=(\"-idirafter\"")
                || s.starts_with("args+=(\"-I\"")
        })
        .collect::<Vec<_>>();
    let [guard, host, other, joined, rewrite] = rules.as_slice() else {
        return Err("未识别的 Zig 头文件搜索规则".into());
    };
    Ok(json!({
        "-I path": {"when":guard, "then":host, "else":other},
        "-Ipath": {"when":joined, "then":rewrite}
    }))
}

fn dependencies(target: &str, script: &str, triple: &str) -> Result<Value> {
    let (missing, build) = guarded(script, "make -C ")?;
    let (condition, append) = guarded(script, "pkg_config_path=")?;
    let probe = between(script, "  chmod +x ", "\nelse")?;
    let mut inputs = json!({
        "source": MUSL,
        "runner_temp": assigned(script, "runner_temp")?,
        "tool_root": assigned(script, "tool_root")?.replace("${TARGET}", target),
        "libcap": {
            "version": assigned(script, "libcap_version")?,
            "sha256": assigned(script, "libcap_sha256")?,
            "root": assigned(script, "libcap_root")?,
            "prefix": assigned(script, "libcap_prefix")?,
            "pkgconfig_dir": assigned(script, "libcap_pkgconfig_dir")?,
            "build_when": missing, "AR": assigned(build, "AR")?, "RANLIB": assigned(build, "RANLIB")?
        },
        "PKG_CONFIG_ALLOW_CROSS": exported(script, "PKG_CONFIG_ALLOW_CROSS")?,
        "PKG_CONFIG_PATH": {
            "initial": assigned(script, "pkg_config_path")?, "when": condition,
            "append": assigned(append, "pkg_config_path")?,
            "export": exported(script, "PKG_CONFIG_PATH")?
        },
        "sysroot_initial": assigned(script, "sysroot")?,
        "sysroot_probe": assigned(probe, "sysroot")?.replace("${zig_target}", triple)
    });
    for name in ["${pkg_config_path_var}", "${pkg_config_libdir_var}"] {
        inputs[env_name(script, target, name)?] = exported(script, name)?.into();
    }
    for (name, alias) in [
        ("BORING_BSSL_SYSROOT", "${boring_sysroot_var}"),
        ("PKG_CONFIG_SYSROOT_DIR", "${pkg_config_sysroot_var}"),
    ] {
        let (when, body) = guarded(script, &format!("echo \"{name}="))?;
        let key = env_name(body, target, alias)?;
        inputs[name] = json!({
            "when": when, "global": exported(body, name)?, (key): exported(body, alias)?
        });
    }
    Ok(inputs)
}

fn linux_workflow(target: &str, workflow: &str) -> Result<Value> {
    let install = "name: Install musl build tools";
    let invocation = format!(r#"run: bash "${{GITHUB_WORKSPACE}}/{MUSL}""#);
    if !workflow.lines().any(|line| line.trim() == invocation) {
        return Err(format!("缺少 {MUSL} 的调用").into());
    }
    let setup = between(workflow, "name: Install Zig", install)?;
    let version = between(setup, "version: ", "\n")?;
    let aws = between(workflow, "target_no_jitter=\"", "\"")?;
    let key = aws
        .replace("${{ matrix.target }}", target)
        .replace('-', "_");
    let step = "name: Build bwrap and export digest";
    let bwrap = between(workflow, step, "name: Cargo build")?;
    let raw_path = between(bwrap, "bwrap_path=\"", "\"")?;
    let path = raw_path.replace("${target}", target);
    let mut lines = bwrap.lines().map(str::trim);
    let build = lines
        .find(|s| s.starts_with("cargo build ") && s.ends_with("--bin bwrap"))
        .ok_or("缺少 bwrap 编译步骤")?;
    if build != r#"cargo build --target "$target" --release --timings --bin bwrap"# {
        return Err("bwrap 的 Cargo 参数未经核对".into());
    }
    let strip = lines
        .find(|s| s.starts_with("strip ") && s.ends_with("\"$bwrap_path\""))
        .ok_or("缺少 bwrap 精简步骤")?;
    let digest = lines
        .find(|s| s.starts_with("digest=\"$(sha256sum \"$bwrap_path\""))
        .ok_or("缺少精简后的 bwrap 摘要")?;
    let export = r#"echo "CODEX_BWRAP_SHA256=${digest}" >> "$GITHUB_ENV""#;
    if !lines.any(|s| s == export) {
        return Err("未将 bwrap 摘要交给主程序".into());
    }
    Ok(json!({
        "source": RELEASE, "zig_version": version,
        "AWS_LC_SYS_NO_JITTER_ENTROPY": exported(workflow, "AWS_LC_SYS_NO_JITTER_ENTROPY")?,
        (key): exported(workflow, "${target_no_jitter}")?,
        "bwrap": {
            "command": build.replace("\"$target\"", target),
            "strip": strip.replace("\"$bwrap_path\"", &path),
            "CODEX_BWRAP_SHA256": digest.replace("\"$bwrap_path\"", &path)
        }
    }))
}

fn native(target: &str, script: &str) -> Result<Value> {
    let subst = between(script, "zig_target=\"${TARGET/", "}\"")?;
    let (from, to) = subst.split_once('/').ok_or("未识别的 Zig 目标")?;
    let triple = target.replacen(from, to, 1);
    let guard = script
        .lines()
        .find(|s| s.starts_with("if command -v zig "))
        .ok_or("缺少 Zig 探测条件")?;
    let zig = between(script, guard, "  chmod +x ")?;
    let mut wrappers = zig
        .lines()
        .filter(|s| s.starts_with("exec \"${zig_bin}\" "))
        .map(|s| s.replace("${zig_target}", &triple));
    let cc = between(zig, "  cc=\"", "\"")?;
    let cxx = between(zig, "  cxx=\"", "\"")?;
    let (c, cpp) = zig.split_once("\nexec ").ok_or("缺少 Zig 包装命令")?;
    let linker = between(script, "cargo_linker_var=\"", "\"")?;
    let linker = linker.replace("${TARGET^^}", &target.to_ascii_uppercase());
    let mut inputs = json!({
        "zig_when": guard, "zig_target": triple,
        "zigcc": wrappers.next().ok_or("缺少 Zig C 包装命令")?,
        "zigcxx": wrappers.next().ok_or("缺少 Zig C++ 包装命令")?,
        "zig_includes": {"zigcc":zig_includes(c)?, "zigcxx":zig_includes(cpp)?},
        "dependencies": dependencies(target, script, &triple)?,
        "OPENSSL_CC": between(script, "OPENSSL_CC=\"", "\"")?,
        "libcap_CC": between(script, "\n    CC=\"", "\"")?,
        (linker.replace('-', "_")): exported(script, "${cargo_linker_var}")?,
        "CMAKE_ARGS": exported(script, "CMAKE_ARGS")?
    });
    for name in [
        "CC",
        "TARGET_CC",
        "${target_cc_var}",
        "CMAKE_C_COMPILER",
        "CXX",
        "TARGET_CXX",
        "${target_cxx_var}",
        "CMAKE_CXX_COMPILER",
    ] {
        let path = match exported(script, name)? {
            "${cc}" => cc,
            "${cxx}" => cxx,
            _ => return Err(format!("{name} 指向未知编译器").into()),
        };
        inputs[env_name(script, target, name)?] = path.into();
    }
    Ok(inputs)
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
    upgrade::musl(target, script, &compiler, fallback, &flags)?;
    let mut cflags = between(script, "cflags=\"", "\"")?.to_owned();
    let mut cxxflags = between(script, "cxxflags=\"", "\"")?.to_owned();
    let c_target = between(script, "if [[ \"${TARGET}\" == \"", "\" ]]; then")?;
    if target == c_target {
        cflags.push_str(between(script, "cflags=\"${cflags}", "\"")?);
        cxxflags.push_str(between(script, "cxxflags=\"${cxxflags}", "\"")?);
    }
    Ok(json!({
        "source": MUSL, "linker_candidates": [compiler, fallback],
        "native": native(target, script)?,
        "CODEX_MUSL_RELEASE_LINK_FLAGS": switch, "rustflags": flags,
        "CFLAGS": cflags, "CXXFLAGS": cxxflags,
    }))
}

fn platform(target: &str, workflow: &str, config: &Value, script: &str) -> Result<Value> {
    if target.ends_with("-pc-windows-msvc") {
        let cfg = r#"cfg(all(windows, target_env = "msvc"))"#;
        upgrade::msvc(config, cfg, target)?;
        let common = &config["target"][cfg]["rustflags"];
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
        let mut options = linux(target, workflow, script).map_err(|e| format!("{MUSL} {e}"))?;
        options["workflow_inputs"] = linux_workflow(target, workflow)?;
        Ok(options)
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
        let matrix = upgrade::matrix(path, &workflow)?;
        let stable = between(&workflow, "STABLE_GIT_COMMIT=\"", "\"")?;
        let bins = "\"${build_args[@]}\"";
        let command = upgrade::command(path, &workflow)?;
        for target in matrix {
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
            let start = workflow
                .find(&bundle)
                .ok_or_else(|| format!("{path} {target} 缺少 primary 发行包"))?;
            let section = workflow[start..].split("\n          - ").next().unwrap();
            let names = between(section, "binaries: \"", "\"")
                .map_err(|_| format!("{path} {target} 缺少 primary.binaries"))?;
            if !names.split_ascii_whitespace().any(|s| s == "codex")
                || names.split_ascii_whitespace().any(|s| s.starts_with('-'))
            {
                return Err(format!("{path} {target} 未识别的 primary.binaries 参数").into());
            }
            let args = names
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
    Ok(json!({
        "tag": pin.tag, "commit": pin.commit, "patched_commit": head,
        "toolchain": { "source": TOOLCHAIN, "channel": channel },
        "manifest": MANIFEST, "config": CONFIG, "release": release, "targets": targets,
        "JEMALLOC_SYS_WITH_MALLOC_CONF": config["env"]["JEMALLOC_SYS_WITH_MALLOC_CONF"],
        "profile_diff": diff
    }))
}

pub(super) fn check(repo: &Path, pin: &Pin) -> Result<()> {
    let report = report(repo, pin).map_err(|e| format!("上游 {} 阻断对齐，{e}", pin.commit))?;
    println!("{report}");
    if report["profile_diff"] != json!([]) {
        return Err(format!("补丁改变发行配置 {}", report["profile_diff"]).into());
    }
    Ok(())
}
