// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只记录已启动的 Host 命令。无法识别时不回显参数，也不影响编译。
use crate::ci::PLATFORMS;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::process::Command;

pub(super) fn record(run: &mut Value, keys: &[String], cmd: &Command) {
    if matches!(keys, [key] if key == "host") {
        run["host_command"] = capture(cmd).unwrap_or_else(|| json!({"status": "unrecognized"}));
    }
}

fn version_component(s: &str) -> bool {
    !s.is_empty() && s.len() <= 3 && s.bytes().all(|b| b.is_ascii_digit())
}

pub(in crate::ci::build) fn capture(cmd: &Command) -> Option<Value> {
    let program = cmd.get_program().to_str()?;
    if !matches!(program, "cargo" | "mbx") {
        return None;
    }
    let args = cmd
        .get_args()
        .map(OsStr::to_str)
        .collect::<Option<Vec<_>>>()?;
    let args = args.strip_prefix(&["build", "--locked", "--release"])?;
    let args = args.strip_prefix(&["-p", "codex-cli", "--bin", "cm"])?;
    let ["--target", target, "--timings"] = args else {
        return None;
    };
    PLATFORMS
        .iter()
        .find(|p| p.target().unwrap_or(p.host) == *target)?;

    // 只读配方在 Command 上明确设置的值。路径、包装器和继承环境不进入此记录。
    let mut overrides = json!({});
    let mut channel = None;
    let mut commit = None;
    for (name, value) in cmd.get_envs() {
        let name = name.to_str()?;
        if let Some(field) = name.strip_prefix("CARGO_PROFILE_RELEASE_") {
            let value = value?.to_str()?;
            let key = match (field, value) {
                ("SPLIT_DEBUGINFO", "packed") if target.ends_with("-apple-darwin") => {
                    "split-debuginfo"
                }
                _ => return None,
            };
            overrides[key] = json!(value);
        } else if name == "STABLE_GIT_COMMIT" {
            let value = value?.to_str()?;
            if !crate::ci::plan::candidate::is_sha(value) {
                return None;
            }
            commit = Some(value);
        } else if name == "RUSTUP_TOOLCHAIN" {
            let value = value?.to_str()?;
            let mut parts = value.split('.');
            if parts.clone().count() != 3 || !parts.all(version_component) {
                return None;
            }
            channel = Some(value);
        }
    }
    Some(json!({
        "status": "recorded",
        "program": program,
        "action": "build",
        "locked": true,
        "profile": "release",
        "package": "codex-cli",
        "bin": "cm",
        "explicit_target": target,
        "timings": true,
        "rustup_channel": channel,
        "STABLE_GIT_COMMIT": commit,
        "release_overrides": overrides,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci::Platform;
    use crate::ci::build::{Cache, recipe};

    fn upstream() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel='1.99.1'\n",
        )
        .unwrap();
        dir
    }

    fn evidence(cmd: &Command) -> Value {
        let mut run = json!({});
        record(&mut run, &["host".into()], cmd);
        run["host_command"].take()
    }

    #[test]
    fn records_explicit_host_targets_and_release_overrides() {
        let dir = upstream();
        let root = dir.path();
        for platform in PLATFORMS {
            let target = platform.target().unwrap_or(platform.host);
            let overrides = if target.ends_with("-apple-darwin") {
                json!({"split-debuginfo":"packed"})
            } else {
                json!({})
            };
            for (mode, program) in [(Cache::Sccache, "cargo"), (Cache::Mbx, "mbx")] {
                let mut cmd = recipe::host(root, root, platform, mode).unwrap();
                cmd.env("CARGO_REGISTRY_TOKEN", "private-token")
                    .env("CARGO_TARGET_DIR", "private/path");
                let expected = json!({
                    "status": "recorded", "program": program, "action": "build",
                    "locked": true, "profile": "release", "package": "codex-cli", "bin": "cm",
                    "explicit_target": target, "timings": true, "rustup_channel": "1.99.1",
                    "STABLE_GIT_COMMIT": null,
                    "release_overrides": overrides,
                });
                assert_eq!(evidence(&cmd), expected);
                assert_eq!(
                    evidence(cmd.arg("--timings")),
                    json!({"status":"unrecognized"})
                );
            }
        }
    }

    #[test]
    fn omits_other_units_and_never_echoes_unknown_inputs() {
        let dir = upstream();
        let root = dir.path();
        let linux = Platform::find("linux-x64").unwrap();
        let build = || recipe::host(root, root, linux, Cache::Sccache).unwrap();
        let mut run = json!({});
        record(&mut run, &["mod-test".into()], &build());
        assert_eq!(run, json!({}));

        let rejected = json!({"status": "unrecognized"});
        for args in [
            ["--config", "private-token"],
            ["--target", "private/path"],
            ["--timings", "--timings"],
        ] {
            assert_eq!(evidence(build().args(args)), rejected);
        }
        for key in [
            "RUSTUP_TOOLCHAIN",
            "CARGO_PROFILE_RELEASE_LTO",
            "STABLE_GIT_COMMIT",
        ] {
            assert_eq!(evidence(build().env(key, "private-token")), rejected);
        }
        let cmd = build();
        let mut other = Command::new("private/cargo");
        assert_eq!(evidence(other.args(cmd.get_args())), rejected);

        let mut bare = Command::new("cargo");
        let observed = evidence(bare.args(cmd.get_args()));
        assert_eq!(observed["release_overrides"], json!({}));
        assert!(observed["rustup_channel"].is_null());
    }
}
