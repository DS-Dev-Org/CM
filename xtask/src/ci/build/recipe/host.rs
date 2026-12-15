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
