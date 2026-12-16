// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Metadata commands have no path to native registration or Core sessions.
use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::LoadError;
use crate::{loader, mod_lock, runtime_plan};

pub enum Command {
    List,
    Plan,
    Doctor,
    Lock,
    CheckLock,
}

impl super::Store<'_> {
    pub fn inspect(&self, command: Command) -> Result<Value, LoadError> {
        let super::OpenOptions {
            home,
            config: options,
        } = self.0;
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
                    .map(|slot| (slot.clone(), home.join(slot), None))
                    .collect()
            };
            let mut mods = BTreeMap::new();
            let mut input_pins = Vec::new();
            let mut stored_trees = Vec::new();
            let executable = loader::current_executable()
                .map_err(|e| LoadError::input("host_identity", "", &e.to_string()))?;
            let host = runtime_plan::HostIdentity::read(&executable)?;
            for (slot, path, expected) in paths {
                let candidate = if let Some(sha) = &expected {
                    managed
                        .as_ref()
                        .expect("managed package")
                        .generation
                        .verified[&slot]
                        .candidate(&path, sha)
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
                let verified = managed
                    .as_ref()
                    .is_some_and(|s| s.generation.provenance.contains_key(&id));
                let declared = json!({"id":id, "tier":if verified {"verified"}else{"unlisted"},
                "disabled_reason":candidate.unavailable,"enabled":false,"extensions":[],
                "version": candidate.manifest.version, "format_version": candidate.manifest.format_version,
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
            match runtime_plan::build(home, options, runtime_plan::Source::Inspect) {
                Ok(prepared) => {
                    prepared.revalidate()?;
                    ext = prepared.plan().extensions.clone();
                    for (id, info) in &mut mods {
                        let reason = crate::crash::disabled_reason(home, id)?
                            .or_else(|| info["disabled_reason"].as_str().map(str::to_string))
                            .or_else(|| {
                                if prepared.plan().mods.contains_key(id) {
                                    return None;
                                }
                                Some(
                                    ext.notices
                                        .iter()
                                        .find(|note| {
                                            note.split(|c: char| {
                                                !c.is_ascii_alphanumeric()
                                                    && !matches!(c, '_' | '-' | '.')
                                            })
                                            .any(|word| word == id)
                                        })
                                        .cloned()
                                        .unwrap_or_else(|| "Disabled by user".into()),
                                )
                            });
                        info["enabled"] = json!(reason.is_none());
                        info["disabled_reason"] = json!(reason);
                        let occupancy=ext.bindings.iter().filter(|b|b.owner==*id).map(|b|{
                        let module=match b.point{
                            "module.disable"=>Some(b.resource().to_owned()),
                            "ui.slot.statusbar.right"|"ui.statusbar.replace"=>Some("statusbar".into()),
                            "tool.schedule"|"model.request"=>Some(b.point.into()),
                            p if p.starts_with("tool.")=>Some(format!("tools.{}",b.resource())),
                            p if p.starts_with("command.")=>Some(format!("commands.{}",b.resource())),
                            _=>None,
                        };
                        json!({"point":b.point,"resource":b.resource(),"module":module,"owner":id,"active":b.active && reason.is_none(),"stability":b.stability})
                    }).collect::<Vec<_>>();
                        info["replaces"] = json!(
                            occupancy
                                .iter()
                                .filter(|o| o["active"] == true
                                    && o["point"].as_str().is_some_and(|s| s.ends_with(".replace")))
                                .map(|o| &o["resource"])
                                .collect::<Vec<_>>()
                        );
                        info["disables"] = json!(
                            ext.disabled
                                .iter()
                                .filter(|(_, owners)| reason.is_none() && owners.contains(id))
                                .map(|(name, _)| name)
                                .collect::<Vec<_>>()
                        );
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
                json!({"schema_version":1,"command":"list","generation":managed.as_ref().map(|s|&s.generation_id),"mods":mods,"disabled":ext.disabled,"notices":ext.notices,"already_native_executed":false}),
            ));
        }
        if managed.is_some() && matches!(command, Command::Lock) {
            crate::profile::Transaction::begin(home, crate::package::managed_identity()?)?
                .commit(options)?;
            managed = crate::profile::snapshot(home)?;
        }
        let doctor = matches!(command, Command::Doctor);
        let prepared = runtime_plan::build(
            home,
            options,
            if doctor {
                runtime_plan::Source::Inspect
            } else {
                runtime_plan::Source::Strict
            },
        )?;
        if !matches!(command, Command::Lock) {
            prepared.revalidate()?;
        }
        let lock_state = if let Some(snapshot) = &managed {
            if prepared
                .baseline_lock
                .clone()
                .unwrap_or_else(|| loader::hash(&mod_lock::canonical(prepared.plan())))
                != snapshot.generation.lock_sha256
            {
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
            json!({"schema_version":1,"notices":prepared.plan().extensions.notices, "secret_storage":prepared.settings.locations,"plan":prepared.plan(),"plan_sha256":prepared.plan().sha256(),
        "distribution": managed.as_ref().map(|s| s.generation.installed.keys().map(|id| {
            (id.clone(), s.generation.provenance.get(id).map(crate::provenance::Proof::summary)
                .unwrap_or_else(|| json!({"status":"unverified_provenance","native_sandbox":false})))
        }).collect::<BTreeMap<_, _>>()),
        "lock_sha256":loader::hash(&mod_lock::canonical(prepared.plan())),"lock":lock_state,
        "already_native_executed":false,"qualification":{"verified":false}}),
        ))
    }
}
