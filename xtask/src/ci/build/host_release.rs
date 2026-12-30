// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 记录配方实际消费的字段。调度、采样和报告信息不参与复用判断。
use super::{Cache, Platform, Result, meter::host_command, recipe::host};
use crate::ci::fingerprint::{hash_file, sha};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn settings(cmd: &Command, source: &Value, platform: &Platform) -> Result<Value> {
    let mut recorded = host_command::capture(cmd).ok_or("无法核对 Host 命令")?;
    let reference = &source["targets"][platform.reference];
    let mut profile = source["release"].clone();
    for (key, value) in recorded["release_overrides"].as_object().unwrap() {
        profile[key] = value.clone();
    }
    if profile != reference["profile"]
        || recorded["rustup_channel"] != source["toolchain"]["channel"]
        || recorded["explicit_target"] != platform.reference
        || reference["STABLE_GIT_COMMIT"] != "$(git rev-parse HEAD)"
    {
        return Err(format!("{} 的命令与锁定发行设置不符", platform.name).into());
    }
    let mut native = json!({});
    for (key, value) in cmd.get_envs() {
        let Some(key @ ("CFLAGS" | "LIBSQLITE3_FLAGS" | "_LINK_" | "SOURCE_DATE_EPOCH")) =
            key.to_str()
        else {
            continue;
        };
        let value = value.and_then(|v| v.to_str()).ok_or("原生编译环境")?;
        let known = match key {
            "_LINK_" => value == "/Brepro",
            "SOURCE_DATE_EPOCH" => value.parse::<u64>().is_ok(),
            _ => reference["platform"][key] == value,
        };
        if !known {
            return Err(format!("未识别的 Host 环境 {key}").into());
        }
        native[key] = json!(value);
    }
    for key in ["CFLAGS", "LIBSQLITE3_FLAGS"] {
        if platform.host.ends_with("-windows-msvc") && reference["platform"][key] != native[key] {
            return Err(format!("Windows 平台缺少 {key}").into());
        }
    }
    if platform.reference.ends_with("-linux-musl") {
        let env = cmd.get_envs().collect::<BTreeMap<_, _>>();
        let flags = env
            .get(std::ffi::OsStr::new("RUSTFLAGS"))
            .and_then(|v| (*v)?.to_str())
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>();
        let arch = platform.reference.split_once('-').unwrap().0;
        let key = format!(
            "CARGO_TARGET_{}_LINKER",
            platform.reference.to_ascii_uppercase().replace('-', "_")
        );
        let linker = env
            .get(std::ffi::OsStr::new(&key))
            .and_then(|v| (*v)?.to_str());
        if reference["platform"]["rustflags"] != json!(flags)
            || linker != Some(format!("/usr/bin/{arch}-linux-musl-gcc").as_str())
        {
            return Err("musl 链接器或发行参数不一致".into());
        }
        native["linker"] = json!(linker);
        native["rustflags"] = json!(flags);
    }
    recorded["effective_profile"] = profile;
    recorded["native"] = native;
    Ok(recorded)
}

pub(super) fn plan(
    root: &Path,
    upstream: &Path,
    platform: &Platform,
    mode: Cache,
    report: &mut Value,
) -> Result<(Command, BTreeMap<String, String>)> {
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy().to_ascii_uppercase();
        if matches!(
            key.as_str(),
            "CODEX_BWRAP_SHA256" | "CODEX_BWRAP_SOURCE_DIR" | "CODEX_SKIP_BWRAP_BUILD"
        ) {
            return Err("禁止从环境替换沙箱来源或摘要".into());
        }
        if key.starts_with("CARGO_PROFILE_RELEASE_")
            || matches!(
                key.as_str(),
                "RUSTFLAGS" | "CARGO_ENCODED_RUSTFLAGS" | "LINK" | "_LINK_"
            )
            || (key.starts_with("CARGO_TARGET_")
                && (key.ends_with("_RUSTFLAGS") || key.ends_with("_LINKER")))
        {
            return Err("检测到继承的发行或链接覆盖，请清除后重新核对".into());
        }
    }
    let source = crate::upstream::host_release(root)?;
    let mut cmd = host(root, upstream, platform, mode)?;
    let commit = source["patched_commit"].as_str().ok_or("缺少标记")?;
    cmd.env("STABLE_GIT_COMMIT", commit);
    let command = settings(&cmd, &source, platform)?;
    let config = hash_file(&upstream.join(".cargo/config.toml"))?;
    let tools = &report["environments"]["worker"]["tools"];
    let keys: &[&str] = if platform.host.ends_with("-windows-msvc") {
        &["msvc", "msvc_target", "linker", "windows_sdk"]
    } else if platform.host.ends_with("-apple-darwin") {
        &["clang", "linker", "apple_sdk", "xcode", "deployment"]
    } else {
        &["cc", "linker"]
    };
    let mut link = json!({});
    for key in keys {
        let value = tools[*key]["value"]
            .as_str()
            .ok_or_else(|| format!("缺少 {key}"))?;
        link[*key] = json!(value);
    }
    if platform.reference.ends_with("-linux-musl") {
        let driver = command["native"]["linker"]
            .as_str()
            .ok_or("缺少 musl 驱动")?;
        let ld = if platform.name == "linux-x64" {
            "/usr/bin/ld.lld"
        } else {
            "/usr/bin/ld"
        };
        link["musl-gcc"] = hash_file(Path::new(driver))?.into();
        link["ld"] = hash_file(Path::new(ld))?.into();
    }
    // rustc 会把依赖源码路径写入程序，冷构建与常规构建的 Cargo 目录不同。
    let home = std::env::var_os("CARGO_HOME")
        .filter(|path| !path.is_empty())
        .map(|path| upstream.join(path))
        .or_else(|| std::env::home_dir().map(|path| path.join(".cargo")))
        .ok_or("无法确定 Host 的 Cargo 目录")?;
    let cargo_home = sha(home.as_os_str().as_encoded_bytes());
    report["host_release"] = json!({
        "cm":report["sha"], "upstream":source["commit"], "tree":source["tree"],
        "STABLE_GIT_COMMIT":source["patched_commit"], "config":config,
        "reference":platform.reference, "workflow":source["targets"][platform.reference]["workflow"],
        "command":command, "tools":link, "cargo_home_sha256":cargo_home,
    });
    let mut inputs = BTreeMap::from([
        ("upstream/runtime".into(), "shared-mod-host-v3".into()),
        ("upstream/cargo_home".into(), cargo_home),
        ("upstream/command".into(), command.to_string()),
        ("upstream/link".into(), link.to_string()),
        ("upstream/.cargo/config.toml".into(), config),
        ("upstream/STABLE_GIT_COMMIT".into(), commit.into()),
        (
            "upstream/tree".into(),
            source["tree"].as_str().ok_or("缺少补丁树")?.into(),
        ),
    ]);
    if mode == Cache::Sccache && platform.reference.ends_with("-linux-musl") {
        let wrapper = root.join("xtask/src/ci/build/recipe/host-sccache.sh");
        let digest = hash_file(&wrapper)?;
        cmd.env("CM_HOST_SCCACHE", super::tools::sccache(root, platform))
            .env("RUSTC_WRAPPER", wrapper);
        report["host_release"]["epoch_wrapper"] = json!(digest);
        inputs.insert("upstream/epoch_wrapper".into(), digest);
    }
    Ok((cmd, inputs))
}

pub(super) fn bundle(
    upstream: &Path,
    platform: &Platform,
    cmd: &mut Command,
    report: &mut Value,
) -> Result<String> {
    let start = std::time::Instant::now();
    let mut build = super::command(upstream, cmd.get_program());
    for (key, value) in cmd.get_envs() {
        if let Some(value) = value {
            build.env(key, value);
        } else {
            build.env_remove(key);
        }
    }
    let path = super::host_binary(upstream, platform).with_file_name("bwrap");
    super::run_command(build.args([
        "build",
        "--locked",
        "--target",
        platform.reference,
        "--release",
        "--timings",
        "--bin",
        "bwrap",
    ]))?;
    super::run_command(
        super::command(upstream, "strip")
            .args(["--strip-debug", "--strip-unneeded"])
            .arg(&path),
    )?;
    let version = super::capture(super::command(upstream, &path).arg("--version"))?;
    if !String::from_utf8(version.stdout)?.contains("bubblewrap") {
        return Err("未生成可用的 bwrap".into());
    }
    let digest = hash_file(&path)?;
    cmd.env("CODEX_BWRAP_SHA256", &digest);
    report["bwrap"] = json!({"sha256":digest,"size":path.metadata()?.len(),
        "duration_us":start.elapsed().as_micros(),"target":platform.reference});
    Ok(digest)
}

pub(super) fn separate(
    root: &Path,
    binary: &Path,
    platform: &Platform,
    report: &mut Value,
    trace: &[u8],
) -> Result {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let target = platform.reference;
    let output = root.join("target/ci-symbols");
    let mut cmd = super::command(root, python);
    let channel = report["host_release"]["command"]["rustup_channel"]
        .as_str()
        .ok_or("缺少 Host 工具链")?;
    cmd.args(["-I", "-B", "xtask/src/ci/symbols.py", "--host", channel])
        .arg(binary)
        .arg(target)
        .arg(&output);
    if let Some(digest) = report["bwrap"]["sha256"].as_str() {
        cmd.arg(digest);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let sent = child.stdin.take().ok_or("缺少观测管道")?.write_all(trace);
    let result = child.wait_with_output()?;
    sent?;
    if !result.status.success() {
        return Err(format!("{target} 链接或符号核对失败").into());
    }
    let mut pair: Value = serde_json::from_slice(&result.stdout)?;
    report["host_link"] = pair
        .as_object_mut()
        .and_then(|p| p.remove("host_link"))
        .ok_or("缺少链接记录")?;
    let link = &report["host_link"]["link"];
    if target.ends_with("-linux-musl")
        && (link["gcc"]["sha256"] != report["host_release"]["tools"]["musl-gcc"]
            || link["ld"]["sha256"] != report["host_release"]["tools"]["ld"])
    {
        return Err("实际 musl 驱动或链接器与 Host 指纹不匹配".into());
    }
    let archive = output.join(format!("cm-{}-symbols.tar.gz", platform.name));
    if pair["target"] != target
        || pair["program"]["sha256"] != hash_file(binary)?
        || pair["symbols"]["sha256"] != hash_file(&archive)?
        || pair["bwrap"]["sha256"] != report["bwrap"]["sha256"]
        || pair["function"] != "main"
    {
        return Err(format!("{target} 符号与运行文件不匹配").into());
    }
    report["host_symbols"] = pair;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_profile_and_commands_agree_across_pipelines() -> Result {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::write(
            root.join("rust-toolchain.toml"),
            "[toolchain]\nchannel='1.99.1'\n",
        )?;
        let profile = json!({"lto":"thin", "debug":"line-tables-only", "strip":false,
            "codegen-units":4, "split-debuginfo":"off"});
        for p in crate::ci::PLATFORMS {
            let mut expected = profile.clone();
            if p.name.starts_with("macos") {
                expected["split-debuginfo"] = json!("packed");
            }
            let mut reference = json!({"toolchain":{"channel":"1.99.1"}, "release":profile});
            let mut native = json!({});
            if p.name.starts_with("linux-") {
                native["rustflags"] = if p.name == "linux-x64" {
                    json!([
                        "-Cllvm-args=--addrsig",
                        "-Clink-arg=-fuse-ld=lld",
                        "-Clink-arg=-Wl,--icf=safe,-z,pack-relative-relocs"
                    ])
                } else {
                    json!([])
                };
            }
            if p.name.starts_with("windows") {
                native["CFLAGS"] = json!("-DCURL_ENABLE_NTLM");
                if p.name == "windows-x64" {
                    native["LIBSQLITE3_FLAGS"] = json!("SQLITE_DISABLE_INTRINSIC");
                }
            }
            reference["targets"][p.reference] = json!({"STABLE_GIT_COMMIT":"$(git rev-parse HEAD)",
                "profile":expected, "platform":native});
            if p.name.starts_with("linux-") {
                let mut wrong = host(root, root, p, Cache::Sccache)?;
                wrong.env("RUSTFLAGS", "-C target-feature=-crt-static");
                assert!(settings(&wrong, &reference, p).is_err());
            }
            let mut standard = settings(&host(root, root, p, Cache::Sccache)?, &reference, p)?;
            let mut mbx = settings(&host(root, root, p, Cache::Mbx)?, &reference, p)?;
            assert_eq!(standard["program"].take(), "cargo");
            assert_eq!(mbx["program"].take(), "mbx");
            assert_eq!(standard, mbx);
            assert_eq!(standard["effective_profile"], expected);
            let mut bad = host(root, root, p, Cache::Sccache)?;
            bad.env("CARGO_PROFILE_RELEASE_LTO", "false");
            assert!(settings(&bad, &reference, p).is_err());
        }
        Ok(())
    }
}
