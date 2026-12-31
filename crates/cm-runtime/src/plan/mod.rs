// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Data-only planning and owned input snapshots. No native entry runs here.
pub mod lock;
mod order;
pub use order::{Binding, Extensions};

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
use crate::manifest::{Contribution, Dependency, Manifest, Resource};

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
    pub extensions: Extensions,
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
    pub(crate) overrides: crate::config::Options,
    pub(crate) settings: crate::settings::Inputs,
    pub(crate) verified: BTreeMap<String, loader::Verified>,
    pub(crate) baseline_lock: Option<String>,
    pub(crate) selected: BTreeMap<String, loader::Candidate>,
    pub(crate) config_bytes: BTreeMap<String, Vec<u8>>,
    inventory: Option<Inventory>,
    pub(crate) managed: Option<crate::profile::Snapshot>,
    pins: Vec<(String, InputPin)>,
    config_present: bool,
    installation_order: Vec<String>,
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
        self.settings.revalidate()?;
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

/// 只为已载入的贡献重新选择顺序和所有者。受管配置和锁文件由原来的事务校验。
pub(crate) struct Choices {
    home: PathBuf,
    declared: Vec<Binding>,
    order: Vec<String>,
    dependencies: order::Edges,
    digest: Option<String>,
    initial: Extensions,
    overrides: crate::config::Options,
}
impl Choices {
    pub(crate) fn new(prepared: &PreparedPlan) -> Result<Option<Self>, LoadError> {
        if prepared.managed.is_some() || crate::mod_lock::present(&prepared.home)? {
            return Ok(None);
        }
        let plan = prepared.plan();
        Ok(Some(Self {
            home: prepared.home.clone(),
            declared: plan.extensions.bindings.clone(),
            order: prepared.installation_order.clone(),
            dependencies: plan.dependency_edges.iter().cloned().collect(),
            digest: plan.config.sha256.clone(),
            initial: plan.extensions.clone(),
            overrides: prepared.overrides.clone(),
        }))
    }
    pub(crate) fn read(&self) -> Result<Extensions, String> {
        let path = self.home.join("cm-runtime.toml");
        let mut selection = if exists(&path)? {
            let (bytes, pin) = loader::read_input(&path, loader::MAX_MANIFEST)?;
            if Some(pin.sha256()) == self.digest.as_deref() {
                return Ok(self.initial.clone());
            }
            let sel = crate::config::Selection::parse(&bytes)?;
            pin.revalidate()?;
            sel
        } else {
            crate::config::absent(vec![])
        };
        selection.enabled.clone_from(&self.order);
        selection
            .apply(&self.overrides)
            .map_err(|e| e.to_string())?;
        let hooks = self
            .declared
            .iter()
            .map(|b| (b.key(), (b.owner.as_str(), b.contribution.clone())))
            .collect();
        let (mut ext, _) =
            order::resolve(hooks, &self.dependencies, &selection).map_err(|e| e.to_string())?;
        crate::ext::tools::validate(&ext)?;
        for module in crate::modules::MODULES
            .iter()
            .filter(|m| m.timing == crate::modules::Timing::Restart)
        {
            ext.disabled.remove(module.id);
            if let Some(owners) = self.initial.disabled.get(module.id) {
                ext.disabled.insert(module.id.into(), owners.clone());
            }
        }
        Ok(ext)
    }
}

pub(crate) fn reserved(id: &str) -> bool {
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

#[cfg(test)]
use crate::manifest::Kind;

fn resolve(
    selected: &BTreeMap<String, (Manifest, String)>,
    selection: &crate::config::Selection,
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
                    &format!("missing {} {}", dependency.id, dependency.version),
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
            let point = crate::ext::point(&contribution.kind);
            if contribution.kind == crate::ext::Kind::TuiCommand
                && !contribution.resource.starts_with('/')
            {
                contribution.resource.insert(0, '/');
            }
            if contribution.description.is_none()
                && let Some(entry) = manifest
                    .commands
                    .as_ref()
                    .and_then(|m| m.entries.iter().find(|e| e.id == contribution.id))
            {
                contribution.description = Some(entry.help.clone());
            }
            if let Some(range) = &manifest.cm_api {
                point
                    .check_since(range)
                    .map_err(|msg| failure("compatibility", id, Some(&contribution.id), &msg))?;
            }
            point.validate(id, contribution).map_err(|msg| {
                failure("contribution_contract", id, Some(&contribution.id), &msg)
            })?;
            if !manifest
                .compat
                .required_capabilities
                .contains(&contribution.capability)
            {
                return Err(failure(
                    "contribution_contract",
                    id,
                    Some(&contribution.id),
                    "capability missing from required_capabilities",
                ));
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
    let (extensions, hook_edges) = order::resolve(hooks, &dependency_edges, selection)?;
    crate::ext::tools::validate(&extensions)
        .map_err(|msg| failure("contribution_contract", "", None, &msg))?;
    let initialization_order = stable_order(
        selected.keys().cloned().collect(),
        &dependency_edges,
        "dependency_cycle",
    )?;
    let mut phases: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for item in extensions.bindings.iter().filter(|b| b.active) {
        phases
            .entry(item.point.to_owned())
            .or_default()
            .push(item.key());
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
        extensions,
    })
}

pub fn prepare(home: &Path) -> Result<PreparedPlan, LoadError> {
    build(home, &crate::config::Options::default(), Source::Strict)
}

pub(crate) enum Source<'a> {
    Strict,
    Load,
    Inspect,
    Startup,
    Latest,
    Managed(&'a crate::profile::Snapshot),
    Upgrade {
        source: &'a crate::profile::Snapshot,
        variants: &'a BTreeMap<String, (PathBuf, String)>,
        host: Option<&'a HostIdentity>,
    },
}

/// 启用时严格报错。启动时同一轮先移除双方，再递归停用缺依赖的使用者。
fn startup_selection(
    enabled: &mut BTreeSet<String>,
    manifests: &BTreeMap<String, Manifest>,
) -> Vec<String> {
    let mut notes = vec![];
    let mut omit = BTreeSet::new();
    for id in enabled.iter() {
        for other in &manifests[id].conflicts {
            if enabled.contains(other) {
                omit.extend([id.clone(), other.clone()]);
                notes.push(format!(
                    "Conflicting mods {id} and {other} disabled. Choose one in enabled."
                ));
            }
        }
    }
    enabled.retain(|id| !omit.contains(id));
    loop {
        omit.clear();
        for id in enabled.iter() {
            for dep in &manifests[id].dependencies {
                let present = enabled.contains(&dep.id);
                if !present && dep.optional {
                    continue;
                }
                let compatible = present
                    && semver::VersionReq::parse(&dep.version).is_ok_and(|range| {
                        semver::Version::parse(&manifests[&dep.id].version)
                            .is_ok_and(|v| range.matches(&v))
                    });
                if !compatible {
                    notes.push(format!(
                        "{id} disabled: requires {} {}",
                        dep.id, dep.version
                    ));
                    omit.insert(id.clone());
                }
            }
        }
        if omit.is_empty() {
            break;
        }
        enabled.retain(|id| !omit.contains(id));
    }
    notes
}

pub(crate) fn build(
    home: &Path,
    options: &crate::config::Options,
    source: Source<'_>,
) -> Result<PreparedPlan, LoadError> {
    let executable = loader::current_executable()
        .map_err(|e| LoadError::input("host_identity", "", &e.to_string()))?;
    let load = matches!(source, Source::Load | Source::Startup | Source::Latest);
    let publishing = matches!(source, Source::Managed(_));
    let cached = load || matches!(source, Source::Inspect | Source::Strict);
    let startup = matches!(source, Source::Startup | Source::Latest | Source::Inspect);
    let empty = BTreeMap::new();
    let (managed, variants, host) = match source {
        Source::Strict | Source::Load | Source::Inspect | Source::Startup => {
            (crate::profile::snapshot(home)?, &empty, None)
        }
        Source::Latest => (crate::profile::snapshot_for(home, false)?, &empty, None),
        Source::Managed(snapshot) => (Some(snapshot.clone()), &empty, None),
        Source::Upgrade {
            source,
            variants,
            host,
        } => (Some(source.clone()), variants, host.cloned()),
    };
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
            .map(|slot| (slot.clone(), home.join(slot), None))
            .collect()
    };
    let mut candidates = BTreeMap::new();
    let mut verified = BTreeMap::new();
    let mut pins = Vec::new();
    let mut trees = Vec::new();
    let mut snapshot_bytes = 0_usize;
    for (directory, package, expected) in packages {
        let candidate = if cached && let Some(sha) = expected.as_deref() {
            managed
                .as_ref()
                .expect("managed candidate")
                .generation
                .verified[&directory]
                .candidate(&package, sha)
        } else if expected.is_some() && !variants.contains_key(&directory) {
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
        if publishing {
            verified.insert(directory.clone(), loader::Verified::capture(&candidate)?);
        }
        if !startup && let Some(reason) = &candidate.unavailable {
            return Err(failure("input_drift", &directory, None, reason));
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
            {
                let mut ids: Vec<_> = candidates
                    .keys()
                    .filter(|id| !candidates[*id].path.starts_with(home.join("dev")))
                    .cloned()
                    .collect();
                ids.sort_by_key(|id| candidates[id].pins.first().map(|p| p.modified()));
                crate::config::absent(ids)
            },
            None,
        )
    };
    if let Some(snapshot) = &managed {
        if !cached && snapshot.generation.config_sha256 != config_sha {
            return Err(failure(
                "input_drift",
                "",
                None,
                "managed configuration changed; use cm launch to validate the next generation",
            ));
        }
        let gen_ = &snapshot.generation;
        selection.enabled = gen_
            .installation_order
            .iter()
            .chain(
                gen_.installed
                    .keys()
                    .filter(|id| !gen_.installation_order.contains(id)),
            )
            .filter(|id| gen_.enabled.contains(*id))
            .cloned()
            .collect();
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
    let mut notes = if startup {
        let notes = startup_selection(&mut enabled, &manifests);
        selection.enabled.retain(|id| enabled.contains(id));
        notes
    } else {
        vec![]
    };
    let state_contracts = candidates
        .iter()
        .filter_map(|(id, candidate)| {
            crate::state::declaration(&candidate.manifest, &candidate.content_sha256)
                .transpose()
                .map(|result| result.map(|owner| (id.clone(), owner)))
        })
        .collect::<Result<BTreeMap<_, _>, LoadError>>()?;
    let disk = selection.runtime();
    let legacy = selection.apply(options)?;
    let runtime_override = legacy.overrides.len() != options.overrides.len();
    if !cached && runtime_override {
        selection.replace_runtime(disk);
    }
    let (mut config_bytes, config_identities) =
        selection.resolve(&legacy, &manifests, managed.is_some())?;
    let identity = match host {
        Some(identity) => identity,
        None => HostIdentity::read(&executable)?,
    };
    let make_plan = |enabled: &BTreeSet<String>,
                     selection: &crate::config::Selection|
     -> Result<RuntimePlan, LoadError> {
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
            selection,
            identity.clone(),
            ConfigIdentity {
                present: config_present,
                sha256: config_sha.clone(),
                mods: config_identities.clone(),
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
            .map(|(id, c)| (id.clone(), c.content_sha256.clone()))
            .collect();
        for (id, module) in &mut plan.mods {
            module
                .content_tree_sha256
                .clone_from(&candidates[id].content_sha256);
        }
        Ok(plan)
    };
    let mut baseline_lock = None;
    if cached
        && let Some(snapshot) = &managed
        && (runtime_override || snapshot.generation.config_sha256 != config_sha)
    {
        let effective = selection.runtime();
        selection.replace_runtime(snapshot.generation.runtime.clone());
        let mut base = make_plan(&enabled, &selection)?;
        base.config.present = snapshot.generation.config_sha256.is_some();
        base.config
            .sha256
            .clone_from(&snapshot.generation.config_sha256);
        baseline_lock = Some(loader::hash(&lock::canonical(&base)));
        selection.replace_runtime(effective);
    }
    let mut plan = make_plan(&enabled, &selection)?;
    for (id, candidate) in &candidates {
        if let Some(reason) = &candidate.unavailable {
            enabled.remove(id);
            notes.push(format!("{id} disabled: {reason}"));
        }
    }
    if enabled.len() != plan.mods.len() {
        baseline_lock.get_or_insert_with(|| loader::hash(&lock::canonical(&plan)));
        notes.extend(startup_selection(&mut enabled, &manifests));
        selection.enabled.retain(|id| enabled.contains(id));
        plan = make_plan(&enabled, &selection)?;
    }
    if !startup
        && let Some(b) = plan
            .extensions
            .bindings
            .iter()
            .find(|b| b.point == "tool.wrap" && b.resource() == "web_search")
        && !plan
            .extensions
            .bindings
            .iter()
            .any(|b| b.point == "tool.replace" && b.resource() == "web_search")
    {
        return Err(failure(
            "contribution_contract",
            &b.owner,
            Some(&b.contribution.id),
            "wrapping web_search requires an active tool.replace:web_search mod",
        ));
    }
    plan.extensions.notices.extend(notes);
    for id in plan.mods.keys() {
        let candidate = &candidates[id];
        candidate.verify().map_err(|e| {
            let mut error = failure("package_input", id, None, &e);
            error.field = Some("binary.native".into());
            error.at(home, &candidate.path)
        })?;
    }
    let mut settings = crate::settings::Inputs::default();
    if cached && managed.is_some() {
        for (id, manifest) in &manifests {
            if !manifest.settings.is_empty() {
                let active = load
                    && enabled.contains(id)
                    && (!crate::fs::keyring::VIA_PARENT || manifest.binary.is_some());
                let values = settings.resolve(home, id, &manifest.settings, active)?;
                config_bytes.insert(id.clone(), crate::config::json_bytes(&values));
            }
        }
    }
    candidates.retain(|id, _| enabled.contains(id));
    Ok(PreparedPlan {
        overrides: options.clone(),
        settings,
        baseline_lock,
        verified,
        selected: candidates,
        config_bytes,
        home: home.into(),
        inventory,
        managed,
        pins,
        config_present,
        installation_order: selection.enabled,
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
        } else if cfg!(target_os = "macos") {
            serde_json::json!({"path":"mod.dylib"})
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
            &crate::config::absent(enabled.iter().map(|s| s.to_string()).collect()),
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
        let sampling = "model.request";
        let concurrency = "tool.schedule";
        let lifecycle = "runtime.lifecycle.v1";
        let manifests = [
            metadata_fixture("budget", Kind::ModelRequest, sampling, sampling),
            metadata_fixture("limits", Kind::ToolSchedule, concurrency, concurrency),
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
        let capability = "tool.schedule";
        let manifests = [
            metadata_fixture("first", Kind::ToolSchedule, capability, capability),
            metadata_fixture("second", Kind::ToolSchedule, capability, capability),
        ];
        let plan = resolve_fixtures(&manifests, &["first", "second"], &[capability]).unwrap();
        assert_eq!(plan.mods.len(), 2);
        assert!(plan.extensions.bindings.iter().all(|b| !b.active));
        assert!(plan.extensions.notices[0].contains("first::fixture, second::fixture"));
    }

    #[test]
    fn explicit_exclusive_choice_only_changes_one_slot() {
        let mut hooks = BTreeMap::new();
        for owner in ["a", "b"] {
            for (id, target) in [("model", "/model"), ("status", "/status")] {
                let spec=serde_json::from_value(serde_json::json!({"id":id,"kind":"command_replace","resource":target,"capability":"command.edit"})).unwrap();
                if id == "model" || owner == "b" {
                    hooks.insert(format!("{owner}::{id}"), (owner, spec));
                }
            }
        }
        let sel = crate::config::Selection::parse(
            b"format_version=2\nenabled=['a','b']\n[exclusive]\n'command.replace:/model'='a'",
        )
        .unwrap();
        let (out, _) = order::resolve(hooks, &BTreeSet::new(), &sel).unwrap();
        assert!(out.active("a", "model") && !out.active("b", "model") && out.active("b", "status"));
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
