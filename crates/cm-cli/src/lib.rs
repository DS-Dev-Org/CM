// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! CM 管理命令的定义与分发。

use std::path::Path;

use clap::Subcommand;
pub use cm_runtime as runtime;
pub use cm_runtime::LoadError;
use cm_runtime::{config, host, metadata};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Subcommand)]
pub enum ManagementCommand {
    /// Inspect mods.
    Mod {
        /// Print structured diagnostics as JSON.
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        command: ModCommand,
    },
    /// Manage the CM installation.
    #[command(name = "self", arg_required_else_help = true)]
    SelfCommand,
}

impl ManagementCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Mod { .. } => "mod",
            Self::SelfCommand => "self",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ModCommand {
    /// Re-enable a mod disabled after a crash.
    Enable { id: String },
    /// List known packages.
    List,
    /// Show the resolved mod plan.
    Plan,
    /// Check package and plan metadata.
    Doctor,
}

pub fn bind_host(codex_version: &str) -> Result<(), LoadError> {
    cm_runtime::init_logging()?;
    host::bind_launch(VERSION, codex_version)
}

pub fn run(command: ManagementCommand, cm_home: &Path) -> Result<(), LoadError> {
    let ManagementCommand::Mod { command, json } = command else {
        return Ok(());
    };
    let options = config::Options::default();
    let value = match command {
        ModCommand::List => metadata::run(cm_home, metadata::Command::List, &options),
        ModCommand::Plan => metadata::run(cm_home, metadata::Command::Plan, &options),
        ModCommand::Doctor => metadata::run(cm_home, metadata::Command::Doctor, &options),
        ModCommand::Enable { id } => cm_runtime::mod_install::run(
            cm_home,
            cm_runtime::mod_install::Command::Enable(&id),
            &options,
        ),
    }
    .inspect_err(|error| {
        if json {
            println!("{}", error.json());
        }
    })?;
    println!("{value}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: ManagementCommand,
    }

    #[test]
    fn help_and_mod_list_are_registered() {
        for group in ["mod", "self"] {
            let help = Cli::try_parse_from(["cm", group, "--help"]).unwrap_err();
            assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
            assert!(help.to_string().contains(&format!("cm {group}")));
        }
        let cli = Cli::try_parse_from(["cm", "mod", "list"]).unwrap();
        assert_eq!(cli.command.name(), "mod");
        assert!(matches!(
            cli.command,
            ManagementCommand::Mod {
                command: ModCommand::List,
                json: false,
            }
        ));
        let cli = Cli::try_parse_from(["cm", "mod", "list", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            ManagementCommand::Mod { json: true, .. }
        ));
    }
}
