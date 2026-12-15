// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 编译配方只负责构造命令，不调度阶段或处理报告。
mod host;
mod mods;
mod tests;

pub(super) use host::host;
pub(super) use mods::test_mod;
pub(super) use tests::tests;

use super::{Platform, Result, TEST_MODS, command, tools, upstream_toolchain};
use crate::ci::{
    SCCACHE_DIR,
    fingerprint::{Fingerprint, Unit},
};
use std::env;
use std::path::Path;
use std::process::Command;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Cache {
    None,
    Sccache,
    Mbx,
}

impl Cache {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Sccache => "sccache",
            Self::Mbx => "mbx",
        }
    }

    pub(super) fn cargo(self, root: &Path, platform: &Platform, directory: &Path) -> Command {
        let mut cargo = command(directory, if self == Self::Mbx { "mbx" } else { "cargo" });
        cargo.envs([
            ("CARGO_PROFILE_DEV_DEBUG", "line-tables-only"),
            ("CARGO_PROFILE_TEST_DEBUG", "line-tables-only"),
        ]);
        if self == Self::Sccache {
            Self::sccache_env(root, platform, &mut cargo);
            cargo
                .env("RUSTC_WRAPPER", tools::sccache(root, platform))
                .env("CARGO_INCREMENTAL", "0");
        } else if self == Self::None {
            cargo.env("CARGO_INCREMENTAL", "0");
        }
        cargo
    }

    pub(super) fn sccache_env(root: &Path, platform: &Platform, cmd: &mut Command) {
        cmd.env("SCCACHE_DIR", root.join(SCCACHE_DIR))
            .env(
                "SCCACHE_CACHE_SIZE",
                env::var("SCCACHE_CACHE_SIZE")
                    .as_deref()
                    .unwrap_or(platform.sccache_size),
            )
            .env("SCCACHE_IDLE_TIMEOUT", "0");
    }
}
