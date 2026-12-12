// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! One immutable metadata graph; no native entry is needed to inspect commands.
use crate::manifest::{Kind, Manifest};
use crate::{LoadError, config, runtime_plan};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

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

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Command {
    pub owner: String,
    pub spec: Declaration,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Graph {
    pub plan_sha256: String,
    entries: Vec<Command>,
}

fn error(message: &str) -> LoadError {
    LoadError::input("command", "", message)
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
        return if commands.is_empty() {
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
        if !valid_name(&manifest.id, &entry.name)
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

impl Graph {
    pub fn from_plan(plan: &runtime_plan::RuntimePlan) -> Result<Self, LoadError> {
        let mut entries = Vec::new();
        let mut names = BTreeSet::new();
        for (owner, module) in &plan.mods {
            if let Some(metadata) = module
                .metadata
                .as_ref()
                .and_then(|value| value.get("commands"))
            {
                let metadata: Metadata = serde_json::from_value(metadata.clone())
                    .map_err(|_| error("invalid planned command metadata"))?;
                for spec in metadata.entries {
                    if !names.insert((spec.section, spec.name.clone())) {
                        return Err(error("duplicate planned command"));
                    }
                    entries.push(Command {
                        owner: owner.clone(),
                        spec,
                    });
                }
            }
        }
        entries
            .sort_by(|a, b| (&a.spec.section, &a.spec.name).cmp(&(&b.spec.section, &b.spec.name)));
        Ok(Self {
            plan_sha256: plan.sha256(),
            entries,
        })
    }

    pub fn prepare(home: &Path, options: &config::Options) -> Result<Self, LoadError> {
        let prepared = runtime_plan::prepare_options(home, options)?;
        prepared.revalidate()?;
        Self::from_plan(prepared.plan())
    }

    pub fn entries(&self, section: Section) -> impl Iterator<Item = &Command> {
        self.entries
            .iter()
            .filter(move |item| item.spec.section == section)
    }
    pub fn get(&self, section: Section, name: &str) -> Option<&Command> {
        self.entries(section).find(|entry| entry.spec.name == name)
    }

    /// Called with names from the actual Host command registry before insertion.
    pub fn check_names(
        &self,
        section: Section,
        occupied: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<(), LoadError> {
        let occupied: BTreeSet<_> = occupied
            .into_iter()
            .map(|name| name.as_ref().to_owned())
            .collect();
        for command in self.entries(section) {
            if occupied.contains(&command.spec.name) {
                let mut error = LoadError::input(
                    "command_name_collision",
                    &command.owner,
                    "command collides with an actual Host builtin/dynamic command",
                );
                error.contribution = Some(command.spec.id.clone());
                error.resource = Some(command.spec.name.clone());
                return Err(error);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn contribution_name_includes_the_abi_limit() {
        let prefix = "example__";
        let name = format!(
            "{prefix}{}",
            "x".repeat(cm_abi::MAX_CONTRIBUTION_NAME_BYTES - prefix.len())
        );
        assert!(super::valid_name("example", &name));
        assert!(!super::valid_name("example", &(name + "x")));
    }
}
