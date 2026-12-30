// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::{Cache, Platform, Result, upstream_toolchain};
use std::path::Path;
use std::process::Command;

pub(in crate::ci::build) fn host(
    root: &Path,
    upstream: &Path,
    platform: &Platform,
    mode: Cache,
) -> Result<Command> {
    let toolchain = upstream_toolchain(upstream)?;
    let mut build = mode.cargo(root, platform, upstream);
    build.env("RUSTUP_TOOLCHAIN", toolchain);
    build.env_remove("CARGO_PROFILE_DEV_DEBUG");
    build.env_remove("CARGO_PROFILE_TEST_DEBUG");
    let target = platform.reference;
    // macOS 上 libgit2 的 SecureTransport 在拉取 V8 的 Chromium 子模块时会中断。
    // 与 Windows 一样走系统 Git，保留 Cargo.lock 固定的修订和 HTTPS 校验。
    if platform.host.ends_with("-apple-darwin") {
        build.env("CARGO_NET_GIT_FETCH_WITH_CLI", "true");
        build.env("CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO", "packed");
    } else if target.ends_with("-linux-musl") {
        let arch = target.split_once('-').unwrap().0;
        let linker = format!(
            "CARGO_TARGET_{}_LINKER",
            target.to_ascii_uppercase().replace('-', "_")
        );
        build.env(linker, format!("/usr/bin/{arch}-linux-musl-gcc"));
        if arch == "x86_64" {
            build.env("RUSTFLAGS", "-Cllvm-args=--addrsig -Clink-arg=-fuse-ld=lld -Clink-arg=-Wl,--icf=safe,-z,pack-relative-relocs");
        }
        if let Some(epoch) = crate::upstream::pinned_epoch(root)? {
            build.env("SOURCE_DATE_EPOCH", epoch.to_string());
        }
    } else if platform.host.ends_with("-windows-msvc") {
        build.env("_LINK_", "/Brepro");
        build.env("CFLAGS", "-DCURL_ENABLE_NTLM");
        if target.starts_with("x86_64") {
            build.env("LIBSQLITE3_FLAGS", "SQLITE_DISABLE_INTRINSIC");
        }
    }
    build.args([
        "build",
        "--locked",
        "--release",
        "-p",
        "codex-cli",
        "--bin",
        "cm",
        "--target",
        target,
        "--timings",
    ]);
    build.env("CARGO_TARGET_DIR", upstream.join("target"));
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci::capture;
    use std::fs;

    #[test]
    fn host_epoch_follows_the_pin_instead_of_patch_replay() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let repo = root.join("target/upstream/codex");
        let upstream = repo.join("codex-rs");
        fs::create_dir_all(&upstream)?;
        fs::write(
            upstream.join("rust-toolchain.toml"),
            "[toolchain]\nchannel='1.99.1'\n",
        )?;
        let git = || {
            let mut cmd = Command::new("git");
            cmd.current_dir(&repo)
                .args(["-c", "user.name=CM", "-c", "user.email=cm@example.org"]);
            cmd
        };
        capture(git().args(["init", "--quiet"]))?;
        let mut pins = Vec::new();
        for seconds in ["1700000000", "1700000123"] {
            capture(
                git()
                    .env("GIT_COMMITTER_DATE", format!("@{seconds} +0000"))
                    .args(["commit", "--allow-empty", "--no-gpg-sign", "-m", seconds]),
            )?;
            let sha = capture(git().args(["rev-parse", "HEAD"]))?;
            pins.push((String::from_utf8(sha.stdout)?, seconds));
        }
        let pin = |sha: &str| {
            fs::write(
                root.join("upstream.toml"),
                format!(
                    "repository='fixture'\ntag='rust-v1'\ncommit='{}'\nbranch='cm/integration'\n",
                    sha.trim()
                ),
            )
        };
        assert!(crate::upstream::pinned_epoch(root).is_err());
        pin(&"0".repeat(40))?;
        assert!(crate::upstream::pinned_epoch(root).is_err());
        for (sha, seconds) in pins {
            pin(&sha)?;
            for platform in crate::ci::PLATFORMS {
                for cache in [Cache::Sccache, Cache::Mbx] {
                    let cmd = host(root, &upstream, platform, cache)?;
                    let value = |name: &str| {
                        cmd.get_envs()
                            .find(|(key, _)| *key == name)
                            .and_then(|(_, v)| v?.to_str())
                    };
                    assert_eq!(
                        value("SOURCE_DATE_EPOCH"),
                        platform.name.starts_with("linux-").then_some(seconds)
                    );
                    assert_eq!(
                        value("_LINK_").is_some_and(|s| s.ends_with("/Brepro")),
                        platform.name.starts_with("windows-")
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn apple_host_uses_system_git_for_locked_submodules_in_both_pipelines() {
        let repo = tempfile::tempdir().unwrap();
        fs::write(
            repo.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel='1.99.1'\n",
        )
        .unwrap();
        for target in ["macos-arm64", "macos-x64", "linux-x64", "windows-x64"] {
            let platform = Platform::find(target).unwrap();
            for cache in [Cache::Sccache, Cache::Mbx] {
                let cmd = host(repo.path(), repo.path(), platform, cache).unwrap();
                let cli = cmd.get_envs().any(|(k, v)| {
                    k == "CARGO_NET_GIT_FETCH_WITH_CLI" && v == Some("true".as_ref())
                });
                assert_eq!(cli, target.starts_with("macos-"));
                assert!(cmd.get_args().any(|arg| arg == "--locked"));
            }
        }
    }
}
