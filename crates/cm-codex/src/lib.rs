// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Codex 与 CM 命令、启动和扩展 API 的接线。

#[cfg(all(target_os = "linux", not(target_env = "musl")))]
compile_error!("Linux cm requires the static musl distribution target");

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use cm_cli::LoadError;
pub use cm_cli::ManagementCommand;

pub mod commands;
pub mod extension;
pub mod model_io;
pub mod security;
pub mod tools;
pub mod ui;

pub fn binary_name() -> &'static str {
    "cm"
}

pub fn configure_cli(command: clap::Command) -> clap::Command {
    static VERSION: OnceLock<String> = OnceLock::new();
    let version: &'static str =
        VERSION.get_or_init(|| format!("{}-{}", env!("CM_UPSTREAM_VERSION"), cm_cli::VERSION));
    commands::decorate(command)
        .name(binary_name())
        .bin_name(binary_name())
        .arg(
            clap::Arg::new("cm_safe_mode")
                .long("safe-mode")
                .help("Start without any mods. Use as the first argument.")
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            clap::Arg::new("cm_set")
                .long("cm-set")
                .value_name("KEY=VALUE")
                .help("Override a CM setting for this launch. Use before the command.")
                .action(clap::ArgAction::Append),
        )
        .version(version)
        .long_version(version)
        .override_usage("cm [OPTIONS] [PROMPT]\n       cm [OPTIONS] <COMMAND> [ARGS]")
        .mut_subcommand("exec", |command| {
            command.override_usage(
                "cm exec [OPTIONS] [PROMPT]\n       cm exec [OPTIONS] <COMMAND> [ARGS]",
            )
        })
}

pub fn startup(codex_home: &Path) -> Result<PathBuf, LoadError> {
    let home = codex_home.join("cm");
    cm_cli::bind_host(env!("CM_UPSTREAM_VERSION"), &home)?;
    Ok(home)
}

pub fn cli(command: ManagementCommand, codex_home: &Path) -> Result<(), LoadError> {
    cm_cli::run(command, &startup(codex_home)?, commands::options())
}
