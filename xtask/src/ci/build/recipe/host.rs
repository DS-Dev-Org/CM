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
    // macOS 上 libgit2 的 SecureTransport 在拉取 V8 的 Chromium 子模块时会中断。
    // 与 Windows 一样走系统 Git，保留 Cargo.lock 固定的修订和 HTTPS 校验。
    if platform.host.ends_with("-apple-darwin") {
        build.env("CARGO_NET_GIT_FETCH_WITH_CLI", "true");
    } else if platform.host.ends_with("-linux-gnu") {
        // M0-04 实验固定到 upstream.toml 中 e238de1 的提交时间。换上游时须重新取值。
        build.env("SOURCE_DATE_EPOCH", "1796775034");
    } else if platform.host.ends_with("-windows-msvc") {
        // 仅给本次 Host 构建的现有 MSVC 链接器追加可复现选项。
        build.env("_LINK_", "/Brepro");
    }
    build.args([
        "build",
        "--locked",
        "--release",
        "-p",
        "codex-cli",
        "--bin",
        "cm",
    ]);
    build.env("CARGO_TARGET_DIR", upstream.join("target"));
    build.env("CARGO_PROFILE_RELEASE_DEBUG", "0");
    build.env("CARGO_PROFILE_RELEASE_LTO", "false");
    build.env("CARGO_PROFILE_RELEASE_STRIP", "symbols");
    if let Some(target) = platform.target() {
        build.args(["--target", target]);
    }
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_host_uses_system_git_for_locked_submodules_in_both_pipelines() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel='1.99.1'\n",
        )
        .unwrap();
        for platform in crate::ci::PLATFORMS {
            let target = platform.name;
            for cache in [Cache::Sccache, Cache::Mbx] {
                let cmd = host(repo.path(), repo.path(), platform, cache).unwrap();
                let value = |name: &str| {
                    cmd.get_envs()
                        .find(|(key, _)| *key == name)
                        .and_then(|(_, v)| v?.to_str())
                };
                assert_eq!(
                    value("CARGO_NET_GIT_FETCH_WITH_CLI"),
                    target.starts_with("macos-").then_some("true")
                );
                assert_eq!(
                    value("SOURCE_DATE_EPOCH"),
                    target.starts_with("linux-").then_some("1796775034")
                );
                assert_eq!(
                    value("_LINK_"),
                    target.starts_with("windows-").then_some("/Brepro")
                );
                assert!(cmd.get_args().any(|arg| arg == "--locked"));
            }
        }
    }
}
