// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::{Cache, Fingerprint, Platform, Result, Unit, tools};
use std::env;
use std::path::Path;
use std::process::Command;

pub(in crate::ci::build) fn tests(
    root: &Path,
    platform: &Platform,
    mode: Cache,
    first: &Fingerprint,
) -> Result<Command> {
    let runner = tools::runner(root, platform)?;
    let target = root.join(super::super::nextest::TARGET);
    let mut cmd = mode.cargo(root, platform, root);
    let path = env::join_paths(
        std::iter::once(Path::new(runner.get_program()).parent().unwrap().to_owned())
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )?;
    cmd.env("PATH", path)
        .env("CARGO_TARGET_DIR", &target)
        .args([
            "nextest",
            "list",
            "--locked",
            "--list-type",
            "binaries-only",
            "--message-format",
            "json",
        ]);
    let Unit::Test {
        package,
        target,
        kind_name,
    } = &first.unit
    else {
        return Err("非测试目标".into());
    };
    // Cargo 会合并所选包的依赖特性，完整构建与补建必须使用同一个包范围。
    cmd.args(["-p", package]);
    match kind_name.as_str() {
        "test" => cmd.args(["--test", target]),
        "bin" => cmd.args(["--bin", target]),
        "lib" | "proc-macro" => cmd.arg("--lib"),
        _ => return Err("未知测试类型".into()),
    };

    if platform.name.starts_with("windows-") {
        let mut flags = std::env::var_os("_LINK_").unwrap_or_default();
        flags.push(" /INCREMENTAL:NO /Brepro");
        cmd.env("_LINK_", flags);
    }
    tools::test_environment(root, platform, &mut cmd)?;
    Ok(cmd)
}
