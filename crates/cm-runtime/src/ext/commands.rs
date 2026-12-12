// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! CLI 和斜杠命令共用的目录与拦截协议。
use crate::manifest::{Kind, Manifest};
use crate::plan::Extensions;
use crate::runtime::Hub;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Cli,
    Tui,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Input {
    None,
    Optional,
    Required,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub id: String,
    pub name: String,
    pub help: String,
    pub input: Input,
    pub section: Section,
    pub route: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub version: u32,
    pub entries: Vec<Declaration>,
}

pub(crate) fn valid_name(owner: &str, name: &str) -> bool {
    name.len() <= cm_abi::MAX_CONTRIBUTION_NAME_BYTES
        && name
            .strip_prefix(&format!("{owner}__"))
            .is_some_and(|suffix| !suffix.is_empty())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
}

pub(crate) fn validate_manifest(manifest: &Manifest) -> Result<(), String> {
    let commands: Vec<_> = manifest
        .contributions
        .iter()
        .filter(|item| matches!(item.kind, Kind::CliCommand | Kind::TuiCommand))
        .collect();
    let Some(metadata) = &manifest.commands else {
        return if manifest.format_version == crate::manifest::FORMAT || commands.is_empty() {
            Ok(())
        } else {
            Err("commands: missing metadata".into())
        };
    };
    if metadata.version != 1
        || metadata.entries.is_empty()
        || metadata.entries.len() > 32
        || metadata.entries.len() != commands.len()
    {
        return Err("commands: invalid version/count".into());
    }
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut routes = BTreeSet::new();
    for entry in &metadata.entries {
        let kind = match entry.section {
            Section::Cli => Kind::CliCommand,
            Section::Tui => Kind::TuiCommand,
        };
        if !super::name(&entry.name)
            || entry.help.is_empty()
            || entry.help.len() > 256
            || entry.help.chars().any(char::is_control)
            || entry.route == 0
            || !ids.insert(entry.id.clone())
            || !names.insert((entry.section, entry.name.clone()))
            || !routes.insert(entry.route)
            || !commands
                .iter()
                .any(|item| item.id == entry.id && item.resource == entry.name && item.kind == kind)
        {
            return Err(
                "commands: invalid/duplicate name, help, route or contribution binding".into(),
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub target: String,
    pub builtin: bool,
    pub hidden: Option<String>,
    pub renamed: bool,
    pub attribution: Vec<String>,
    pub help: String,
}

#[derive(Default, Debug)]
pub struct Catalog(pub BTreeMap<String, Entry>);

impl Catalog {
    pub fn build(
        ext: &Extensions,
        builtins: impl IntoIterator<Item = String>,
    ) -> Result<Self, String> {
        let mut entries: BTreeMap<String, Entry> = builtins
            .into_iter()
            .map(|name| {
                let entry = Entry {
                    target: name.clone(),
                    builtin: true,
                    hidden: None,
                    renamed: false,
                    attribution: vec![],
                    help: String::new(),
                };
                (name, entry)
            })
            .collect();
        let commands = || {
            ext.bindings
                .iter()
                .filter(|b| b.active && b.point.starts_with("command."))
        };
        for b in commands().filter(|b| b.point.ends_with(".add")) {
            let name = b.resource().to_owned();
            if entries.contains_key(&name) {
                return Err(format!(
                    "{} cannot add {name}: command already exists. Use command.replace instead.",
                    b.owner
                ));
            }
            entries.insert(
                name.clone(),
                Entry {
                    target: name,
                    builtin: false,
                    hidden: None,
                    renamed: false,
                    attribution: vec![format!("added by {}", b.owner)],
                    help: b.contribution.description.clone().unwrap_or_default(),
                },
            );
        }
        for b in commands().filter(|b| !b.point.ends_with(".add")) {
            let target = b.resource();
            let entry = entries
                .get_mut(target)
                .ok_or_else(|| format!("{}: unknown command {target}", b.owner))?;
            entry
                .attribution
                .push(format!("{} by {}", b.point, b.owner));
        }
        for (name, c) in &mut entries {
            c.hidden = ext.disabled_by(&format!("commands.{name}"));
        }
        for b in commands().filter(|b| b.contribution.name.is_some()) {
            let target = b.resource();
            let entry = &entries[target];
            let prefix = if target.starts_with('/') { "/" } else { "" };
            let name = format!("{prefix}{}", b.contribution.name.as_deref().unwrap());
            if entries.insert(name.clone(), entry.clone()).is_some() {
                return Err(format!("{}: command alias {name} already exists", b.owner));
            }
            if b.point == "command.rename" {
                let original = entries.get_mut(target).unwrap();
                original.renamed = true;
                original.hidden = Some(format!("{} (renamed to {name})", b.owner));
            }
        }
        Ok(Self(entries))
    }
}

#[derive(Debug, Default, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Output {
    pub text: Option<String>,
    pub input: Option<String>,
    pub notice: Option<String>,
    pub confirm: Option<String>,
    pub cancel: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct Outcome {
    pub outputs: Vec<(String, Output)>,
    pub builtin: bool,
    pub cancelled: bool,
}

impl Hub {
    /// 先按序执行拦截，再决定是否需要宿主执行原命令。
    pub async fn command(&self, entry: &Entry, args: &str, after: bool) -> Result<Outcome, String> {
        let name = &entry.target;
        let ext = self.extensions();
        if let Some(owner) = ext
            .disabled_by(&format!("commands.{name}"))
            .or_else(|| entry.hidden.clone().filter(|_| entry.renamed))
        {
            return Err(format!("{name} is hidden by {owner}"));
        }
        let mut result = Outcome {
            builtin: entry.builtin && !after,
            ..Default::default()
        };
        let thread = self.thread();
        let turn = thread.turn();
        let phases: &[&str] = if after {
            &["command.after"]
        } else {
            &[
                "command.before",
                "command.replace",
                "command.cli.add",
                "command.slash.add",
            ]
        };
        for phase in phases {
            for b in ext.at(phase, name) {
                if phase.ends_with(".add") && ext.at("command.replace", name).next().is_some() {
                    continue;
                }
                let request = serde_json::json!({"command":name,"args":args,"phase":phase});
                let mut output: Output = turn.invoke(b, request).await?;
                if let Some(reason) = output.cancel.take() {
                    if *phase != "command.before" {
                        return Err(format!("{}: only command.before may cancel", b.owner));
                    }
                    output.notice = Some(format!("{name} cancelled by {}: {reason}", b.owner));
                    result.cancelled = true;
                    result.builtin = false;
                }
                if *phase != "command.before" {
                    result.builtin = false;
                }
                result.outputs.push((b.owner.clone(), output));
                if result.cancelled {
                    return Ok(result);
                }
            }
        }
        Ok(result)
    }
}
