// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::{Cache, Platform, Result, TEST_MODS, tools};
use std::path::Path;
use std::process::Command;

pub(in crate::ci::build) fn test_mod(
    root: &Path,
    platform: &Platform,
    mode: Cache,
    directory: &Path,
) -> Result<Command> {
    let mut cmd = mode.cargo(root, platform, directory);
    cmd.args(["build", "--lib", "--locked"])
        .env_remove("CARGO_BUILD_TARGET")
        .env("CARGO_TARGET_DIR", root.join(TEST_MODS));
    tools::test_environment(root, platform, &mut cmd)?;
    Ok(cmd)
}
