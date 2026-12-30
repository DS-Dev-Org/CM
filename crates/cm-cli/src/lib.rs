// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! CM 管理命令的定义与分发。

use std::path::{Path, PathBuf};

use clap::Subcommand;
pub use cm_runtime as runtime;
pub use cm_runtime::LoadError;
use cm_runtime::{
    config, host,
    store::{Change, Inspect, OpenOptions, Store},
};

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
    /// Validate and install a local .cmod package.
    Install { file: PathBuf },
    /// Disable a mod at the next turn.
    Disable { id: String },
    /// Uninstall a mod and keep its state.
    Remove { id: String },
    /// Restore a previous generation and its retained checkpoint.
    Rollback { generation: String },
    /// Enable an installed mod or recover it after a crash.
    Enable { id: String },
    /// Show settings or set one field. For a protected field, use --stdin FIELD.
    Config {
        id: String,
        #[arg(value_name = "FIELD=VALUE", conflicts_with = "stdin")]
        assignment: Option<String>,
        #[arg(long, value_name = "FIELD")]
        stdin: Option<String>,
    },
    /// List known packages.
    List,
    /// Show the resolved mod plan.
    Plan,
    /// Check package and plan metadata.
    Doctor,
}

pub fn bind_host(codex_version: &str, home: &Path) -> Result<(), LoadError> {
    cm_runtime::init_logging()?;
    host::bind_launch(VERSION, codex_version, home)
}

fn settings_text(panel: &runtime::store::Report) -> String {
    let mut rows = vec!["CM settings".to_owned()];
    for (id, fields) in panel.as_object().unwrap() {
        rows.push(format!("[{id}]"));
        for (name, field) in fields.as_object().unwrap() {
            let kind = field["type"].as_str().unwrap();
            let info = field["description"].as_str().unwrap();
            let value = if field["secret"] == true {
                format!("<redacted>  cm mod config {id} --stdin {name}")
            } else {
                field["value"].to_string()
            };
            rows.push(format!("  {name} ({kind}) = {value}  {info}"));
        }
    }
    if rows.len() == 1 {
        rows.push("No settings declared.".into());
    }
    rows.join("\n")
}

fn assignment(input: &str) -> Result<(&str, &str), LoadError> {
    input
        .split_once('=')
        .ok_or_else(|| LoadError::input("setting", "", "expected field=value"))
}

pub fn config_panel(home: &Path, args: &str) -> Result<String, LoadError> {
    let config = config::Options::default();
    let store = Store::open(OpenOptions {
        home,
        config: &config,
    })?;
    let args = args.trim();
    let (id, edit) = args
        .split_once(char::is_whitespace)
        .map_or((args, None), |(owner, pair)| (owner, Some(pair.trim())));
    let fields = store.config(
        (!id.is_empty()).then_some(id),
        edit.map(assignment).transpose()?,
        false,
    )?;
    Ok(format!(
        "{}\nEdit with /cm config <id> <field>=<value>",
        settings_text(&fields)
    ))
}

fn configure(
    store: &Store<'_>,
    id: &str,
    edit: Option<String>,
    stdin: Option<String>,
) -> Result<runtime::store::Report, LoadError> {
    use std::io::{IsTerminal, Read};
    if let Some(field) = stdin {
        let mut value = String::new();
        let input = std::io::stdin();
        if input.is_terminal() || input.take(2051).read_to_string(&mut value).is_err() {
            return Err(LoadError::input(
                "setting",
                id,
                "provide a single value through a pipe",
            ));
        }
        return store.config(
            Some(id),
            Some((&field, value.trim_end_matches(['\r', '\n']))),
            true,
        );
    }
    store.config(
        Some(id),
        edit.as_deref().map(assignment).transpose()?,
        false,
    )
}

/// 只读取根命令选项。上游参数值、提示文本、子命令参数和 -- 后的内容原样保留。
pub fn root_options(
    cli: &clap::Command,
    args: &mut Vec<std::ffi::OsString>,
) -> Result<(config::Options, Option<usize>), LoadError> {
    let mut options = config::Options::default();
    let mut index = 1;
    while let Some(raw) = args.get(index) {
        let Some(s) = raw.to_str() else { break };
        if s == "--" {
            break;
        }
        if !s.starts_with('-') {
            return Ok((options, Some(index)));
        }
        if s == "--cm-set" || s.starts_with("--cm-set=") {
            let (end, raw) = if let Some(v) = s.strip_prefix("--cm-set=") {
                (index + 1, Some(v))
            } else {
                (index + 2, args.get(index + 1).and_then(|a| a.to_str()))
            };
            let input = raw
                .filter(|s| s.contains('=') && !s.starts_with('-'))
                .ok_or_else(|| {
                    LoadError::input("configuration", "", "--cm-set expects key=value")
                })?;
            options.overrides.push(input.to_owned());
            args.drain(index..end);
            continue;
        }
        if !s.contains('=')
            && cli.get_arguments().any(|a| {
                (a.get_long()
                    .is_some_and(|l| s.strip_prefix("--") == Some(l))
                    || a.get_short().is_some_and(|c| s == format!("-{c}")))
                    && a.get_action().takes_values()
            })
        {
            index += 1;
        }
        index += 1;
    }
    Ok((options, None))
}

/// 独立验收入口只接受列表查询。普通管理命令仍须绑定当前目录中的 Host。
#[cfg(feature = "gnu-migration")]
pub fn list_gnu(command: ManagementCommand, home: &Path, program: &Path) -> Result<(), LoadError> {
    let ManagementCommand::Mod { command, json } = command else {
        return Err(LoadError::input("migration", "", "expected mod list"));
    };
    let result = match command {
        ModCommand::List => Store::open(OpenOptions {
            home,
            config: &config::Options::default(),
        })
        .and_then(|store| store.list_gnu(program)),
        _ => Err(LoadError::input("migration", "", "expected mod list")),
    };
    let report = result.inspect_err(|error| {
        if json {
            println!("{}", error.json());
        }
    })?;
    if json {
        println!("{report}");
    } else {
        for (id, info) in report["mods"].as_object().unwrap() {
            if info["rebuild_required"] == true {
                println!(
                    "{id} {}  binary.target requires {}, found {}. {}",
                    info["file"].as_str().unwrap(),
                    info["expected"].as_str().unwrap(),
                    info["actual"].as_str().unwrap(),
                    info["next_action"].as_str().unwrap()
                );
            } else {
                println!("{id}  Data only. No native rebuild required.");
            }
        }
    }
    Ok(())
}

pub fn run(
    command: ManagementCommand,
    cm_home: &Path,
    options: &config::Options,
) -> Result<(), LoadError> {
    let ManagementCommand::Mod { command, json } = command else {
        return Ok(());
    };
    let store = Store::open(OpenOptions {
        home: cm_home,
        config: options,
    })?;
    let settings = matches!(command, ModCommand::Config { .. });
    let list = matches!(command, ModCommand::List);
    let doctor = matches!(command, ModCommand::Doctor);
    let value = match command {
        ModCommand::Config {
            id,
            assignment,
            stdin,
        } => configure(&store, &id, assignment, stdin),
        ModCommand::Install { file } => store.change(Change::Install(&file)),
        ModCommand::Disable { id } => store.change(Change::Disable(&id)),
        ModCommand::Remove { id } => store.change(Change::Remove(&id)),
        ModCommand::Rollback { generation } => store.rollback(&generation, None),
        ModCommand::List => store.inspect(Inspect::List),
        ModCommand::Plan => store.inspect(Inspect::Plan),
        ModCommand::Doctor => store.inspect(Inspect::Doctor),
        ModCommand::Enable { id } => store.change(Change::Enable(&id)),
    }
    .inspect_err(|error| {
        if json {
            println!("{}", error.json());
        }
    })?;
    if json {
        println!("{value}");
    } else if settings {
        println!("{}", settings_text(&value));
    } else if list || doctor {
        if let Some(generation) = value["generation"].as_str() {
            println!("Generation {generation}");
        }
        if let Some(mods) = value["mods"].as_object() {
            if mods.is_empty() {
                println!("No installed mods.");
            }
            for (id, info) in mods {
                let status = if info["enabled"] == true {
                    "enabled"
                } else {
                    "disabled"
                };
                println!(
                    "{id} {}  {}  {status}",
                    info["version"].as_str().unwrap_or("?"),
                    info["tier"].as_str().unwrap_or("?")
                );
                if let Some(reason) = info["disabled_reason"].as_str() {
                    println!("  {reason}");
                }
                if let Some(entries) = info["extensions"].as_array() {
                    for e in entries {
                        println!(
                            "  {} {}{}",
                            e["point"].as_str().unwrap_or(""),
                            e["resource"].as_str().unwrap_or(""),
                            if e["active"] == true {
                                ""
                            } else {
                                " (inactive)"
                            }
                        );
                    }
                }
            }
        }
        if doctor {
            println!("Lock {}", value["lock"].as_str().unwrap_or("unknown"));
            if let Some(owners) = value["secret_storage"].as_object() {
                for (owner, fields) in owners {
                    for (field, backend) in fields.as_object().unwrap() {
                        let storage = backend.as_str().unwrap();
                        let path = if storage == "private file" {
                            format!(" secrets/{owner}.toml")
                        } else {
                            String::new()
                        };
                        println!("{owner}.{field}  {storage}{path}");
                    }
                }
            }
        }
        if let Some(notices) = value["notices"].as_array() {
            for n in notices.iter().filter_map(|n| n.as_str()) {
                println!("{n}");
            }
        }
    } else if let Some(generation) = value["generation"].as_str() {
        println!("Active generation {generation}");
    } else if value["queued"] == true {
        println!("Change queued for the next turn.");
    } else {
        println!("{value}");
    }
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
    fn cm_set_respects_prompt_arguments_and_subcommands() {
        let cmd = clap::Command::new("cm").arg(clap::Arg::new("model").long("model"));
        let mut args = [
            "cm",
            "--model",
            "--cm-set=not-a-flag",
            "--cm-set",
            "modules.banner=off",
            "--cm-set=modules.banner=on",
            "exec",
            "--cm-set=x",
        ]
        .map(std::ffi::OsString::from)
        .to_vec();
        let (opts, index) = root_options(&cmd, &mut args).unwrap();
        assert_eq!(opts.overrides, ["modules.banner=off", "modules.banner=on"]);
        assert_eq!(index, Some(3));
        assert_eq!(args.last().unwrap(), "--cm-set=x");
        let mut prompt = vec!["cm".into(), "--".into(), "--cm-set".into()];
        assert!(
            root_options(&cmd, &mut prompt)
                .unwrap()
                .0
                .overrides
                .is_empty()
        );
        assert!(root_options(&cmd, &mut vec!["cm".into(), "--cm-set".into()]).is_err());
    }

    #[test]
    fn help_and_mod_list_are_registered() {
        for (action, value) in [
            ("install", "demo.cmod"),
            ("enable", "demo"),
            ("disable", "demo"),
            ("remove", "demo"),
            ("rollback", "generation"),
        ] {
            Cli::try_parse_from(["cm", "mod", action, value, "--json"]).unwrap();
        }
        Cli::try_parse_from(["cm", "mod", "doctor", "--json"]).unwrap();
        Cli::try_parse_from(["cm", "mod", "config", "translate", "target_lang=en"]).unwrap();
        Cli::try_parse_from(["cm", "mod", "config", "translate", "--stdin", "api_key"]).unwrap();
        assert!(
            Cli::try_parse_from([
                "cm",
                "mod",
                "config",
                "translate",
                "--stdin",
                "api_key",
                "lang=en"
            ])
            .is_err()
        );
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
