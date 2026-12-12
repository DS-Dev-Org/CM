// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Data-only planning and owned input snapshots. No native entry runs here.
pub mod lock;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use serde::Serialize;

use crate::LoadError;
use crate::loader;
use crate::loader::InputPin;
use crate::loader::Inventory;
use crate::manifest::{Contribution, Dependency, Kind, Manifest, Resource};

pub use crate::host::HostIdentity;

const DOMAIN: &str = "cm.runtime-plan.v1";

#[derive(Clone, Debug, Serialize)]
pub struct ConfigIdentity {
    pub present: bool,
    pub sha256: Option<String>,
    pub mods: BTreeMap<String, crate::config::Identity>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlannedMod {
    pub version: String,
    pub manifest_sha256: String,
    pub payload_sha256: Option<String>,
    pub payload_size: u64,
    pub abi: String,
    pub content_tree_sha256: String,
    pub package_format: String,
    pub format_version: u32,
    pub(crate) dependencies: Vec<Dependency>,
    pub metadata: Option<serde_json::Value>,
    pub(crate) contributions: Vec<Contribution>,
    pub(crate) resources: Vec<Resource>,
}

/// Canonical arrays/maps never contain paths, inode numbers, or discovery order.
#[derive(Clone, Debug, Serialize)]
pub struct RuntimePlan {
    pub schema_version: u32,
    pub domain: String,
    pub host: HostIdentity,
    pub config: ConfigIdentity,
    pub candidate_manifests: BTreeMap<String, String>,
    pub candidate_contents: BTreeMap<String, String>,
    pub mods: BTreeMap<String, PlannedMod>,
    pub dependency_edges: Vec<(String, String)>,
    pub initialization_order: Vec<String>,
    pub hook_edges: Vec<(String, String)>,
    pub phases: BTreeMap<String, Vec<String>>,
}

impl RuntimePlan {
    pub fn sha256(&self) -> String {
        // Serialization of these fixed DTOs cannot fail.
        loader::hash(&serde_json::to_vec(self).expect("RuntimePlan serializes"))
    }
}

/// Opaque, process-owned inputs. A serialized RuntimePlan cannot construct this.
pub struct PreparedPlan {
    pub(crate) home: PathBuf,
    pub(crate) selected: BTreeMap<String, loader::Candidate>,
    pub(crate) config_bytes: BTreeMap<String, Vec<u8>>,
    inventory: Option<Inventory>,
    pub(crate) managed: Option<crate::profile::Snapshot>,
    pins: Vec<(String, InputPin)>,
    config_present: bool,
    trees: Vec<(PathBuf, BTreeSet<String>)>,
    plan: RuntimePlan,
    state_contracts: BTreeMap<String, crate::state::Owner>,
}

impl PreparedPlan {
    pub(crate) fn state_contracts(&self) -> &BTreeMap<String, crate::state::Owner> {
        &self.state_contracts
    }

    pub fn plan(&self) -> &RuntimePlan {
        &self.plan
    }

    pub(crate) fn revalidate(&self) -> Result<(), LoadError> {
        self.revalidate_inputs()?;
        let executable = loader::current_executable()
            .map_err(|e| LoadError::input("input_drift", "", &e.to_string()))?;
        let current = HostIdentity::read(&executable)
            .map_err(|e| LoadError::input("input_drift", "", &e.to_string()))?;
        if current != self.plan.host {
            return Err(LoadError::input(
                "input_drift",
                "",
                "current Host differs from the planned Host",
            ));
        }
        Ok(())
    }

    pub(crate) fn revalidate_inputs(&self) -> Result<(), LoadError> {
        let drift = |owner: &str, text: &str| LoadError::input("input_drift", owner, text);
        if let Some(managed) = &self.managed {
            managed.revalidate()?;
        } else if Some(loader::inventory(&self.home).map_err(|e| drift("", &e))?) != self.inventory
        {
            return Err(drift("", "candidate inventory changed"));
        }
        for (owner, pin) in &self.pins {
            pin.revalidate().map_err(|e| drift(owner, &e))?;
        }
        for (package, entries) in &self.trees {
            if loader::directory_entries(package).map_err(|e| drift("", &e))? != *entries {
                return Err(drift("", "package directory entries changed"));
            }
        }
        if !self.config_present
            && exists(&self.home.join("cm-runtime.toml")).map_err(|e| drift("", &e))?
        {
            return Err(drift("", "previously absent configuration now exists"));
        }
        Ok(())
    }
}

fn exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

fn reserved(id: &str) -> bool {
    id == "cm" || id == "core" || id.starts_with("cm.") || id.starts_with("core.")
}

fn failure(code: &str, id: &str, contribution: Option<&str>, message: &str) -> LoadError {
    LoadError::input(code, id, message).owner(id, contribution)
}

fn stable_order(
    nodes: BTreeSet<String>,
    edges: &BTreeSet<(String, String)>,
    code: &str,
) -> Result<Vec<String>, LoadError> {
    let mut incoming: BTreeMap<String, usize> = nodes.iter().map(|id| (id.clone(), 0)).collect();
    for (_, to) in edges {
        *incoming.get_mut(to).expect("edge target was validated") += 1;
    }
    let mut ready: BTreeSet<String> = incoming
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut order = Vec::new();
    while let Some(id) = ready.pop_first() {
        for (_, to) in edges.iter().filter(|(from, _)| from == &id) {
            let count = incoming.get_mut(to).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.insert(to.clone());
            }
        }
        order.push(id);
    }
    if order.len() != nodes.len() {
        let remaining: Vec<_> = nodes
            .difference(&order.iter().cloned().collect())
            .cloned()
            .collect();
        let owner = remaining[0].split("::").next().unwrap_or("");
        return Err(failure(
            code,
            owner,
            remaining.first().map(String::as_str),
            &format!("cycle among {remaining:?}"),
        ));
    }
    Ok(order)
}

fn phase(kind: &Kind) -> &'static str {
    match kind {
        Kind::OutputLimit => "output_limit",
        Kind::Lifecycle => "lifecycle",
        Kind::Tool => "tool",
        Kind::ContextSection => "context_section",
        Kind::SamplingBudget => "sampling_budget",
        Kind::ToolConcurrency => "tool_concurrency",
        Kind::ToolAround | Kind::ToolReplacement => "tool_continuation",
        Kind::ResponseStream => "response_stream",
        Kind::CliCommand => "cli_command",
        Kind::TuiCommand => "tui_command",
    }
}

fn resolve(
    selected: &BTreeMap<String, (Manifest, String)>,
    host: HostIdentity,
    config: ConfigIdentity,
    candidate_manifests: BTreeMap<String, String>,
) -> Result<RuntimePlan, LoadError> {
    let mut dependency_edges = BTreeSet::new();
    let mut hooks: BTreeMap<String, (&str, Contribution)> = BTreeMap::new();
    let mut mods = BTreeMap::new();
    let mut payload_budget = 0_u64;
    let mut resource_budget = 0_u64;
    let mut resource_count = 0;
    let mut runtime_names = BTreeMap::new();
    for (id, (manifest, manifest_sha256)) in selected {
        manifest
            .compatible(&host)
            .map_err(|e| failure("compatibility", id, None, &e))?;
        if reserved(id) {
            return Err(failure("reserved_name", id, None, "reserved Mod namespace"));
        }
        if !manifest
            .compat
            .required_capabilities
            .iter()
            .all(|cap| host.capabilities.contains(cap))
        {
            return Err(failure(
                "unknown_capability",
                id,
                None,
                "Host does not advertise capability",
            ));
        }
        let mut seen = BTreeSet::new();
        for dependency in &manifest.dependencies {
            if dependency.id == *id || !seen.insert(dependency.id.clone()) {
                return Err(failure(
                    "dependency",
                    id,
                    None,
                    "self or duplicate dependency",
                ));
            }
            let Some(other) = selected.get(&dependency.id) else {
                if dependency.optional {
                    continue;
                }
                return Err(failure(
                    "missing_dependency",
                    id,
                    None,
                    &format!("missing {}", dependency.id),
                ));
            };
            let version = semver::Version::parse(&other.0.version).map_err(|_| {
                failure(
                    "dependency_version",
                    id,
                    None,
                    "dependencies: selected version is not SemVer",
                )
            })?;
            let matches = semver::VersionReq::parse(&dependency.version)
                .expect("checked range")
                .matches(&version);
            if !matches {
                return Err(failure(
                    "dependency_version",
                    id,
                    None,
                    &format!("{} requires {}={}", id, dependency.id, dependency.version),
                ));
            }
            dependency_edges.insert((dependency.id.clone(), id.clone()));
        }
        seen.clear();
        for conflict in &manifest.conflicts {
            if !loader::identifier(conflict) || conflict == id || !seen.insert(conflict.clone()) {
                return Err(failure(
                    "conflict",
                    id,
                    None,
                    "invalid or duplicate conflict declaration",
                ));
            }
            if selected.contains_key(conflict) {
                return Err(failure(
                    "declared_conflict",
                    id,
                    None,
                    &format!("conflicting Mods: {id}, {conflict}"),
                ));
            }
        }
        let payload_size = manifest.binary.as_ref().map_or(0, |binary| binary.size);
        let payload_sha256 = manifest.binary.as_ref().map(|binary| binary.sha256.clone());
        payload_budget += payload_size;
        let mut resources = manifest.resources.clone();
        resources.sort_by(|a, b| a.path.cmp(&b.path));
        for resource in &resources {
            resource_count += 1;
            resource_budget = resource_budget
                .checked_add(resource.size)
                .ok_or_else(|| failure("budget", id, None, "resource size overflow"))?;
        }
        let mut contributions = manifest.contributions.clone();
        contributions.sort_by(|a, b| a.id.cmp(&b.id));
        for contribution in &mut contributions {
            if !loader::identifier(&contribution.id) || reserved(&contribution.id) {
                return Err(failure(
                    "reserved_name",
                    id,
                    Some(&contribution.id),
                    "invalid/reserved contribution",
                ));
            }
            let capability = match contribution.kind {
                Kind::Lifecycle => "runtime.lifecycle.v1",
                Kind::Tool => "runtime.tool.v1",
                Kind::ContextSection => "runtime.context_section.v1",
                Kind::SamplingBudget => "core.turn_sampling_budget.v1",
                Kind::ToolConcurrency => "core.turn_tool_concurrency.v1",
                Kind::ToolAround | Kind::ToolReplacement => "core.tool_continuation.v1",
                Kind::ResponseStream => "core.response_stream_observe.v1",
                Kind::CliCommand => "cli.command.v1",
                Kind::TuiCommand => "tui.command.v1",
                Kind::OutputLimit => "core.exec_output_limit.v1",
            };
            let continuation =
                matches!(contribution.kind, Kind::ToolAround | Kind::ToolReplacement);
            let ordered = continuation || contribution.kind == Kind::ResponseStream;
            let valid_resource = if continuation {
                contribution.resource == "exec_command"
            } else if matches!(
                contribution.kind,
                Kind::SamplingBudget
                    | Kind::ToolConcurrency
                    | Kind::ResponseStream
                    | Kind::OutputLimit
            ) {
                contribution.resource == capability
            } else {
                crate::commands::valid_name(id, &contribution.resource)
            };
            if contribution.capability != capability
                || !manifest
                    .compat
                    .required_capabilities
                    .contains(&contribution.capability)
                || !valid_resource
                || contribution.priority != 0
                || (!ordered
                    && (!contribution.order_before.is_empty()
                        || !contribution.order_after.is_empty()))
            {
                return Err(failure(
                    "contribution_contract",
                    id,
                    Some(&contribution.id),
                    "invalid capability, resource or order",
                ));
            }
            if !matches!(
                contribution.kind,
                Kind::ToolAround | Kind::ResponseStream | Kind::OutputLimit
            ) {
                let name = (contribution.kind.clone(), contribution.resource.clone());
                if let Some(previous) =
                    runtime_names.insert(name, format!("{id}::{}", contribution.id))
                {
                    let mut error = failure(
                        if matches!(
                            contribution.kind,
                            Kind::SamplingBudget | Kind::ToolConcurrency | Kind::ToolReplacement
                        ) {
                            "exclusive_conflict"
                        } else {
                            "runtime_name_collision"
                        },
                        id,
                        Some(&contribution.id),
                        &format!(
                            "runtime name {} claimed by {previous} and {id}::{}",
                            contribution.resource, contribution.id
                        ),
                    );
                    error.resource = Some(contribution.resource.clone());
                    error.related_contributions =
                        vec![previous, format!("{id}::{}", contribution.id)];
                    return Err(error);
                }
                if runtime_names.len() > 128 {
                    return Err(failure(
                        "runtime_contribution_limit",
                        id,
                        Some(&contribution.id),
                        "process runtime contribution limit is 128",
                    ));
                }
            }
            for references in [
                &mut contribution.order_before,
                &mut contribution.order_after,
            ] {
                references.sort();
                if references.windows(2).any(|pair| pair[0] == pair[1]) || references.len() > 128 {
                    return Err(failure(
                        "hook_reference",
                        id,
                        Some(&contribution.id),
                        "duplicate/too many order references",
                    ));
                }
            }
            let key = format!("{id}::{}", contribution.id);
            if hooks.insert(key, (id, contribution.clone())).is_some() {
                return Err(failure(
                    "duplicate_contribution",
                    id,
                    Some(&contribution.id),
                    "duplicate contribution",
                ));
            }
        }
        let content_tree_sha256 = loader::hash(
            &serde_json::to_vec(&(manifest_sha256, &payload_sha256, &resources))
                .expect("content tree serializes"),
        );
        mods.insert(
            id.clone(),
            PlannedMod {
                version: manifest.version.clone(),
                manifest_sha256: manifest_sha256.clone(),
                payload_sha256,
                payload_size,
                abi: manifest.cm_api.clone().unwrap_or_else(|| {
                    format!(
                        "{}.{}",
                        manifest.compat.abi_major, manifest.compat.abi_minor_min
                    )
                }),
                content_tree_sha256,
                package_format: "cm.content.v1".into(),
                format_version: manifest.format_version,
                dependencies: manifest.dependencies.clone(),
                metadata: Some(manifest.summary()),
                contributions,
                resources,
            },
        );
    }
    if hooks.len() > 128
        || resource_count > 64
        || payload_budget > 256 * 1024 * 1024
        || resource_budget > 64 * 1024 * 1024
    {
        return Err(failure(
            "budget",
            "",
            None,
            "runtime set exceeds contribution/resource/byte budget",
        ));
    }
    for (key, (owner, hook)) in &hooks {
        if hook.kind == Kind::ToolReplacement
            && let Some((other, _)) = hooks.iter().find(|(_, (_, item))| {
                item.kind == Kind::ToolAround && item.resource == hook.resource
            })
        {
            let mut error = failure(
                "exclusive_conflict",
                owner,
                Some(&hook.id),
                "tool replacement and around composition is unsupported",
            );
            error.resource = Some(hook.resource.clone());
            error.related_contributions = vec![key.clone(), other.clone()];
            return Err(error);
        }
    }
    let mut hook_edges = BTreeSet::new();
    for (key, (owner, contribution)) in &hooks {
        for (references, before) in [
            (&contribution.order_before, true),
            (&contribution.order_after, false),
        ] {
            for reference in references {
                let (_, target) = hooks.get(reference).ok_or_else(|| {
                    failure(
                        "missing_hook",
                        owner,
                        Some(key),
                        &format!("unknown contribution {reference}"),
                    )
                })?;
                if key == reference
                    || contribution.resource != target.resource
                    || phase(&contribution.kind) != phase(&target.kind)
                {
                    return Err(failure(
                        "unsupported_hook_order",
                        owner,
                        Some(key),
                        &format!("self, cross-resource or cross-phase reference {reference}"),
                    ));
                }
                hook_edges.insert(if before {
                    (key.clone(), reference.clone())
                } else {
                    (reference.clone(), key.clone())
                });
            }
        }
    }
    let initialization_order = stable_order(
        selected.keys().cloned().collect(),
        &dependency_edges,
        "dependency_cycle",
    )?;
    let mut phases = BTreeMap::new();
    for name in [
        "output_limit",
        "lifecycle",
        "tool",
        "context_section",
        "sampling_budget",
        "tool_concurrency",
        "tool_continuation",
        "response_stream",
        "cli_command",
        "tui_command",
    ] {
        let nodes: BTreeSet<_> = hooks
            .iter()
            .filter(|(_, (_, hook))| phase(&hook.kind) == name)
            .map(|(key, _)| key.clone())
            .collect();
        let edges: BTreeSet<_> = hook_edges
            .iter()
            .filter(|(from, _)| nodes.contains(from))
            .cloned()
            .collect();
        let order = stable_order(nodes, &edges, "hook_cycle")?;
        if !order.is_empty() {
            phases.insert(name.into(), order);
        }
    }
    Ok(RuntimePlan {
        schema_version: 1,
        domain: DOMAIN.into(),
        host,
        config,
        candidate_manifests,
        candidate_contents: BTreeMap::new(),
        mods,
        dependency_edges: dependency_edges.into_iter().collect(),
        initialization_order,
        hook_edges: hook_edges.into_iter().collect(),
        phases,
    })
}

pub fn prepare(home: &Path) -> Result<PreparedPlan, LoadError> {
    prepare_options(home, &crate::config::Options::default())
}

pub fn prepare_options(
    home: &Path,
    options: &crate::config::Options,
) -> Result<PreparedPlan, LoadError> {
    let executable = loader::current_executable()
        .map_err(|e| LoadError::input("host_identity", "", &e.to_string()))?;
    prepare_inputs(home, &executable, options)
}

fn prepare_inputs(
    home: &Path,
    executable: &Path,
    options: &crate::config::Options,
) -> Result<PreparedPlan, LoadError> {
    prepare_snapshot(home, executable, options, crate::profile::snapshot(home)?)
}

pub(crate) fn prepare_managed(
    home: &Path,
    options: &crate::config::Options,
    snapshot: crate::profile::Snapshot,
) -> Result<PreparedPlan, LoadError> {
    let executable = loader::current_executable()
        .map_err(|e| LoadError::input("host_identity", "", &e.to_string()))?;
    prepare_snapshot(home, &executable, options, Some(snapshot))
}

fn prepare_snapshot(
    home: &Path,
    executable: &Path,
    options: &crate::config::Options,
    managed: Option<crate::profile::Snapshot>,
) -> Result<PreparedPlan, LoadError> {
    prepare_selection(home, executable, options, managed, &BTreeMap::new(), None)
}

pub(crate) fn prepare_upgrade(
    home: &Path,
    options: &crate::config::Options,
    source: &crate::profile::Snapshot,
    variants: &BTreeMap<String, (PathBuf, String)>,
    host: Option<HostIdentity>,
) -> Result<PreparedPlan, LoadError> {
    let executable = loader::current_executable()
        .map_err(|e| LoadError::input("host_identity", "", &e.to_string()))?;
    prepare_selection(
        home,
        &executable,
        options,
        Some(source.clone()),
        variants,
        host,
    )
}

fn prepare_selection(
    home: &Path,
    executable: &Path,
    options: &crate::config::Options,
    managed: Option<crate::profile::Snapshot>,
    variants: &BTreeMap<String, (PathBuf, String)>,
    host: Option<HostIdentity>,
) -> Result<PreparedPlan, LoadError> {
    let inventory = if managed.is_none() {
        Some(loader::inventory(home).map_err(|e| failure("inventory", "", None, &e))?)
    } else {
        None
    };
    let packages: Vec<_> = if let Some(snapshot) = &managed {
        snapshot
            .packages()
            .into_iter()
            .map(|(id, path, sha)| {
                let (path, sha) = variants.get(&id).cloned().unwrap_or((path, sha));
                (id, path, Some(sha))
            })
            .collect()
    } else {
        inventory
            .as_ref()
            .expect("unmanaged inventory")
            .packages
            .keys()
            .map(|slot| (slot.clone(), home.join("mods").join(slot), None))
            .collect()
    };
    let mut candidates = BTreeMap::new();
    let mut pins = Vec::new();
    let mut trees = Vec::new();
    let mut snapshot_bytes = 0_usize;
    for (directory, package, expected) in packages {
        let candidate = if expected.is_some() && !variants.contains_key(&directory) {
            loader::stored_candidate(&package)
        } else {
            loader::candidate(&package)
        }
        .map_err(|mut error| {
            if error.mod_id.is_none() {
                error.mod_id = Some(directory.clone());
            }
            error.at(home, &package)
        })?;
        let manifest = &candidate.manifest;
        if let Some(expected) = expected
            && (candidate.content_sha256 != expected || manifest.id != directory)
        {
            return Err(failure(
                "input_drift",
                &directory,
                None,
                "managed object content/ID differs from its address",
            ));
        }
        snapshot_bytes += candidate.snapshot_size();
        if snapshot_bytes > 256 * 1024 * 1024 {
            return Err(failure(
                "budget",
                &manifest.id,
                None,
                "candidate snapshot byte limit",
            ));
        }
        if !loader::identifier(&manifest.id) {
            return Err(failure("manifest_id", &manifest.id, None, "invalid Mod ID"));
        }
        pins.extend(
            candidate
                .pins
                .iter()
                .cloned()
                .map(|pin| (manifest.id.clone(), pin)),
        );
        if let Some(tree) = &candidate.tree {
            trees.push((package, tree.clone()));
        }
        let id = manifest.id.clone();
        if candidates.insert(id.clone(), candidate).is_some() {
            return Err(failure("duplicate_mod", &id, None, "duplicate Mod ID"));
        }
    }
    let config_path = home.join("cm-runtime.toml");
    let config_present = exists(&config_path).map_err(|e| failure("selection", "", None, &e))?;
    let (mut selection, config_sha) = if config_present {
        let (bytes, pin) = loader::read_input(&config_path, loader::MAX_MANIFEST)
            .map_err(|e| failure("selection", "", None, &e))?;
        let selection = crate::config::Selection::parse(&bytes)
            .map_err(|e| failure("selection", "", None, &e))?;
        let sha = Some(pin.sha256().to_owned());
        pins.push((String::new(), pin));
        (selection, sha)
    } else {
        (
            crate::config::absent(candidates.keys().cloned().collect()),
            None,
        )
    };
    if let Some(snapshot) = &managed {
        if snapshot.generation.config_sha256 != config_sha {
            return Err(failure(
                "input_drift",
                "",
                None,
                "managed configuration changed; use cm launch to validate the next generation",
            ));
        }
        selection.enabled = snapshot.generation.enabled.iter().cloned().collect();
        selection.format_version = 2;
    }
    let mut enabled = BTreeSet::new();
    for id in &selection.enabled {
        if !candidates.contains_key(id) || !enabled.insert(id.clone()) {
            return Err(failure(
                "selection",
                id,
                None,
                "unknown or duplicate selected Mod",
            ));
        }
    }
    let manifests: BTreeMap<_, _> = candidates
        .iter()
        .map(|(id, candidate)| (id.clone(), candidate.manifest.clone()))
        .collect();
    let state_contracts = candidates
        .iter()
        .filter_map(|(id, candidate)| {
            crate::state::declaration(&candidate.manifest, &candidate.content_sha256)
                .transpose()
                .map(|result| result.map(|owner| (id.clone(), owner)))
        })
        .collect::<Result<BTreeMap<_, _>, LoadError>>()?;
    let (config_bytes, config_identities) =
        selection.resolve(options, &manifests, managed.is_some())?;
    let selected: BTreeMap<_, _> = candidates
        .iter()
        .filter(|(id, _)| enabled.contains(*id))
        .map(|(id, candidate)| {
            (
                id.clone(),
                (
                    candidate.manifest.clone(),
                    candidate.manifest_sha256.clone(),
                ),
            )
        })
        .collect();
    let candidate_manifests = candidates
        .iter()
        .map(|(id, candidate)| (id.clone(), candidate.manifest_sha256.clone()))
        .collect();
    let mut plan = resolve(
        &selected,
        match host {
            Some(identity) => identity,
            None => HostIdentity::read(executable)?,
        },
        ConfigIdentity {
            present: config_present,
            sha256: config_sha,
            mods: config_identities,
        },
        candidate_manifests,
    )
    .map_err(|error| {
        if let Some(candidate) = error.mod_id.as_ref().and_then(|id| candidates.get(id)) {
            error.at(home, &candidate.path)
        } else {
            error
        }
    })?;
    plan.candidate_contents = candidates
        .iter()
        .map(|(id, candidate)| (id.clone(), candidate.content_sha256.clone()))
        .collect();
    for (id, module) in &mut plan.mods {
        let candidate = &candidates[id];
        module.content_tree_sha256 = candidate.content_sha256.clone();
        candidate.verify().map_err(|e| {
            let mut error = failure("package_input", id, None, &e);
            error.field = Some("binary.native".into());
            error.at(home, &candidate.path)
        })?;
    }
    candidates.retain(|id, _| enabled.contains(id));
    Ok(PreparedPlan {
        selected: candidates,
        config_bytes,
        home: home.into(),
        inventory,
        managed,
        pins,
        config_present,
        trees,
        plan,
        state_contracts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata_fixture(id: &str, kind: Kind, capability: &str, resource: &str) -> Manifest {
        let binary = if cfg!(windows) {
            serde_json::json!({"path":"mod.dll", "windows_min":"10.0.26100"})
        } else {
            serde_json::json!({"path":"mod.so", "glibc_min":"2.17"})
        };
        let mut binary = binary.as_object().unwrap().clone();
        binary.extend(
            serde_json::json!({
                "size":1, "sha256":"d".repeat(64), "target":loader::TARGET,
                "cpu":loader::CPU, "entry":"cm_mod_entry",
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        serde_json::from_value(serde_json::json!({
            "format_version":4, "id":id, "kind":"sdk", "version":"1.0.0",
            "cm_api":format!("^{}.{}", cm_abi::ABI_MAJOR, cm_abi::ABI_MINOR),
            "binary":binary,
            "compat":{"abi_major":1, "abi_minor_min":0, "abi_minor_max":0,
                "host_api_min":"0.0.0", "required_capabilities":[capability]},
            "contributions":[{"id":"fixture","capability":capability, "resource":resource, "kind":kind}],
            "provenance":{"repository":"https://example.com/cm-fixture","revision":"f".repeat(40),
                "license":"Apache-2.0","release_notes":"Compatibility fixture"}
        })).unwrap()
    }

    fn resolve_fixtures(
        manifests: &[Manifest],
        enabled: &[&str],
        capabilities: &[&str],
    ) -> Result<RuntimePlan, LoadError> {
        let candidates: BTreeMap<_, _> = manifests
            .iter()
            .map(|manifest| (manifest.id.clone(), loader::hash(manifest.id.as_bytes())))
            .collect();
        let selected = manifests
            .iter()
            .filter(|manifest| enabled.contains(&manifest.id.as_str()))
            .map(|manifest| {
                (
                    manifest.id.clone(),
                    (manifest.clone(), candidates[&manifest.id].clone()),
                )
            })
            .collect();
        let record = cm_test_support::FixtureIdentity::record();
        let mut host = HostIdentity::from_record(&record, "b".repeat(64)).unwrap();
        host.capabilities = capabilities.iter().map(|name| (*name).into()).collect();
        resolve(
            &selected,
            host,
            ConfigIdentity {
                present: false,
                sha256: None,
                mods: BTreeMap::new(),
            },
            candidates,
        )
    }

    #[test]
    fn compatible_contributions_resolve_together_and_disabled_mods_stay_inert() {
        let sampling = "core.turn_sampling_budget.v1";
        let concurrency = "core.turn_tool_concurrency.v1";
        let lifecycle = "runtime.lifecycle.v1";
        let manifests = [
            metadata_fixture("budget", Kind::SamplingBudget, sampling, sampling),
            metadata_fixture("limits", Kind::ToolConcurrency, concurrency, concurrency),
            metadata_fixture("audit", Kind::Lifecycle, lifecycle, "audit__event"),
        ];
        let capabilities = [sampling, concurrency, lifecycle];
        let zero = resolve_fixtures(&[], &[], &[]).unwrap();
        assert!(zero.mods.is_empty() && zero.initialization_order.is_empty());
        let planned =
            resolve_fixtures(&manifests, &["budget", "limits", "audit"], &capabilities).unwrap();
        assert_eq!(planned.initialization_order, ["audit", "budget", "limits"]);
        for (_, module) in planned.mods {
            assert_eq!(module.metadata.unwrap()["qualification"]["verified"], false);
        }
        let disabled = resolve_fixtures(&manifests, &[], &capabilities).unwrap();
        assert_eq!(disabled.candidate_manifests.len(), 3);
        assert!(disabled.mods.is_empty() && disabled.initialization_order.is_empty());
    }

    #[test]
    fn exclusive_conflict_names_both_claimants_before_execution() {
        let capability = "core.turn_sampling_budget.v1";
        let manifests = [
            metadata_fixture("first", Kind::SamplingBudget, capability, capability),
            metadata_fixture("second", Kind::SamplingBudget, capability, capability),
        ];
        let error = resolve_fixtures(&manifests, &["first", "second"], &[capability]).unwrap_err();
        assert_eq!(error.code, "exclusive_conflict");
        assert_eq!(
            error.related_contributions,
            ["first::fixture", "second::fixture"]
        );
        assert!(!error.already_native_executed);
    }

    #[test]
    fn stable_topology_is_independent_of_edge_insertion_and_detects_cycles() {
        let nodes = BTreeSet::from(["a".into(), "b".into(), "c".into()]);
        let mut edges = BTreeSet::from([("c".into(), "a".into())]);
        assert_eq!(
            stable_order(nodes.clone(), &edges, "cycle").unwrap(),
            ["b", "c", "a"]
        );
        edges.insert(("a".into(), "c".into()));
        assert!(stable_order(nodes, &edges, "cycle").is_err());
    }
}
