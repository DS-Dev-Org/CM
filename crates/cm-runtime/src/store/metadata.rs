// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Metadata commands have no path to native registration or Core sessions.
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::LoadError;
use crate::config::Options;
use crate::{loader, mod_lock, runtime_plan};

pub enum Command {
    List,
    Plan,
    Doctor,
    Lock,
    CheckLock,
}

pub fn run(home: &Path, command: Command, options: &Options) -> Result<Value, LoadError> {
    tracing::debug!("Checking CM package metadata");
    let mut managed = crate::profile::snapshot(home)?;
    if matches!(command, Command::List) {
        let paths: Vec<_> = if let Some(snapshot) = &managed {
            snapshot
                .packages()
                .into_iter()
                .map(|(id, path, sha)| (id, path, Some(sha)))
                .collect()
        } else {
            loader::inventory(home)
                .map_err(|e| LoadError::input("inventory", "", &e))?
                .packages
                .keys()
                .map(|slot| (slot.clone(), home.join("mods").join(slot), None))
                .collect()
        };
        let mut mods = BTreeMap::new();
        let mut input_pins = Vec::new();
        let mut stored_trees = Vec::new();
        let executable = loader::current_executable()
            .map_err(|e| LoadError::input("host_identity", "", &e.to_string()))?;
        let host = runtime_plan::HostIdentity::read(&executable)?;
        for (slot, path, expected) in paths {
            let candidate = if expected.is_some() {
                loader::stored_candidate(&path)
            } else {
                loader::candidate(&path)
            }
            .map_err(|mut error| {
                if error.mod_id.is_none() {
                    error.mod_id = Some(slot.clone());
                }
                error.at(home, &path)
            })?;
            let id = candidate.manifest.id.clone();
            input_pins.extend(candidate.pins.iter().cloned());
            if let Some(tree) = &candidate.tree {
                stored_trees.push((path, tree.clone()));
            }
            let content = if let Some(expected) = expected {
                let actual = candidate.content_sha256.clone();
                if actual != expected || id != slot {
                    return Err(LoadError::input(
                        "input_drift",
                        &id,
                        "managed object content/ID differs from its address",
                    ));
                }
                actual
            } else {
                candidate.content_sha256.clone()
            };
            let problem = candidate
                .manifest
                .compatible(&host)
                .err()
                .or_else(|| {
                    candidate
                        .manifest
                        .compat
                        .required_capabilities
                        .iter()
                        .find(|cap| !host.capabilities.contains(cap))
                        .map(|cap| format!("compat.required_capabilities: missing {cap}"))
                })
                .map(|reason| {
                    LoadError::input("compatibility", &id, &reason)
                        .at(home, &candidate.path)
                        .json()
                });
            let unsupported = problem.is_some();
            let declared = json!({"version": candidate.manifest.version, "format_version": candidate.manifest.format_version,
                "distribution": managed.as_ref().and_then(|s| s.generation.provenance.get(&id))
                    .map(crate::provenance::Proof::summary).unwrap_or_else(|| json!({"status":"unverified_provenance","native_sandbox":false})),
                "manifest_sha256": candidate.manifest_sha256, "content_sha256": content,
                "metadata": candidate.manifest.summary(),
                "qualification": {"declared":true,"verified":false,"unsupported":unsupported,"reason":problem}});
            candidate.verify().map_err(|e| {
                LoadError::input("package_input", &id, &e).at(home, &candidate.path)
            })?;
            if mods.insert(id.clone(), declared).is_some() {
                return Err(LoadError::input("duplicate_mod", &id, "duplicate Mod ID"));
            }
        }
        for pin in input_pins {
            pin.revalidate()
                .map_err(|e| LoadError::input("input_drift", "", &e))?;
        }
        for (path, entries) in stored_trees {
            if loader::directory_entries(&path)
                .map_err(|e| LoadError::input("input_drift", "", &e))?
                != entries
            {
                return Err(LoadError::input(
                    "input_drift",
                    "",
                    "managed directory changed during list",
                ));
            }
        }
        if let Some(snapshot) = &managed {
            snapshot.revalidate()?;
        }
        let mut ext = runtime_plan::Extensions::default();
        match runtime_plan::prepare_startup(home, options) {
            Ok(prepared) => {
                prepared.revalidate()?;
                ext = prepared.plan().extensions.clone();
                for (id, info) in &mut mods {
                    info["enabled"] = json!(prepared.plan().mods.contains_key(id));
                    let occupancy=ext.bindings.iter().filter(|b|b.owner==*id).map(|b|{
                        let module=match b.point{
                            "module.disable"=>Some(b.resource().to_owned()),
                            "tool.schedule"|"model.request"=>Some(b.point.into()),
                            p if p.starts_with("tool.")=>Some(format!("tools.{}",b.resource())),
                            p if p.starts_with("command.")=>Some(format!("commands.{}",b.resource())),
                            _=>None,
                        };
                        json!({"point":b.point,"resource":b.resource(),"module":module,"owner":id,"active":b.active,"stability":b.stability})
                    }).collect::<Vec<_>>();
                    info["extensions"] = json!(occupancy);
                }
            }
            Err(e)
                if mods
                    .values()
                    .any(|m| m["qualification"]["unsupported"] == true) =>
            {
                ext.notices.push(e.to_string())
            }
            Err(e) => return Err(e),
        }
        return Ok(crate::diagnostics::metadata(
            json!({"schema_version":1,"command":"list","mods":mods,"disabled":ext.disabled,"notices":ext.notices,"already_native_executed":false}),
        ));
    }
    if managed.is_some() && matches!(command, Command::Lock) {
        crate::profile::Transaction::begin(home, crate::package::managed_identity()?)?
            .commit(options)?;
        managed = crate::profile::snapshot(home)?;
    }
    let prepared = runtime_plan::prepare_options(home, options)?;
    if !matches!(command, Command::Lock) {
        prepared.revalidate()?;
    }
    let lock_state = if let Some(snapshot) = &managed {
        if loader::hash(&mod_lock::canonical(prepared.plan())) != snapshot.generation.lock_sha256 {
            return Err(LoadError::input(
                "mod_lock",
                "",
                "managed generation lock is stale; refresh explicitly with cm lock",
            ));
        }
        if matches!(command, Command::Lock) {
            "written"
        } else {
            "current"
        }
    } else {
        match command {
            Command::Lock => {
                mod_lock::write(home, &prepared)?;
                "written"
            }
            Command::CheckLock => {
                mod_lock::check(home, prepared.plan())?;
                "current"
            }
            Command::Doctor if mod_lock::present(home)? => {
                mod_lock::check(home, prepared.plan())?;
                "current"
            }
            Command::Doctor => "absent",
            _ => "not_checked",
        }
    };
    Ok(crate::diagnostics::metadata(
        json!({"schema_version":1,"plan":prepared.plan(),"plan_sha256":prepared.plan().sha256(),
        "distribution": managed.as_ref().map(|s| s.generation.installed.keys().map(|id| {
            (id.clone(), s.generation.provenance.get(id).map(crate::provenance::Proof::summary)
                .unwrap_or_else(|| json!({"status":"unverified_provenance","native_sandbox":false})))
        }).collect::<BTreeMap<_, _>>()),
        "lock_sha256":loader::hash(&mod_lock::canonical(prepared.plan())),"lock":lock_state,
        "already_native_executed":false,"qualification":{"verified":false}}),
    ))
}
