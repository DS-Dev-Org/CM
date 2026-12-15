// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Non-executing ingestion and selection changes, shared by drop-in and explicit CLI.
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::LoadError;
use crate::loader;
use crate::profile::{self, Directory, Transaction};

#[derive(Clone, Copy)]
pub enum Command<'a> {
    Install(&'a Path),
    InstallVerified {
        package: &'a Path,
        receipt: &'a Path,
        bundle: &'a Path,
    },
    ReplaceVerified {
        id: &'a str,
        package: &'a Path,
        from: &'a str,
        receipt: &'a Path,
        bundle: &'a Path,
    },
    Replace {
        id: &'a str,
        package: &'a Path,
        from: &'a str,
    },
    Enable(&'a str),
    Disable(&'a str),
    Remove(&'a str),
    Scan,
}

fn write_staged_package(
    stage: &Directory,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    for (relative, bytes) in files {
        loader::payload_path(&stage.path, relative)?;
        let path = Path::new(relative);
        let mut directory = Directory::open(&stage.path)?;
        if let Some(parent) = path.parent() {
            for part in parent.components() {
                let part = part.as_os_str().to_str().ok_or("non-UTF8 package path")?;
                directory = directory.child(part)?;
            }
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid package name")?;
        #[cfg(feature = "fault-injection")]
        crate::fs::fault::before_copy()?;
        directory.create_file(name, bytes)?;
        directory.sync()?;
    }
    stage.check()?;
    stage.sync()
}

#[derive(Default)]
pub(crate) struct Ingest<'a> {
    pub replacement: Option<(&'a str, &'a str)>,
    pub proof_paths: Option<(&'a Path, &'a Path)>,
    pub preview: bool,
    pub stored: Option<&'a str>,
}

pub(crate) fn ingest(
    transaction: &mut Transaction,
    input: &Path,
    options: Ingest<'_>,
) -> Result<(), LoadError> {
    let Ingest {
        replacement,
        proof_paths,
        preview,
        stored,
    } = options;
    let input = std::path::absolute(input).map_err(|e| profile::failure(&e.to_string()))?;
    let home = &transaction.root.path;
    let host_root = transaction
        .host
        .protected_root()
        .map_err(|e| profile::failure(&e))?;
    if home.starts_with(&input)
        || input.starts_with(host_root)
        || host_root.starts_with(&input)
        || ((input.starts_with(home) || (stored.is_none() && profile::protected(&input)))
            && !input.starts_with(home.join("mods")))
    {
        return Err(profile::failure(
            "input overlaps protected Host/profile/storage/state",
        ));
    }
    let snapshot = if let Some(expected) = stored {
        let snapshot = loader::stored_snapshot(&input)?;
        if snapshot.sha256 != expected {
            return Err(profile::failure("source object changed before copy"));
        }
        snapshot
    } else {
        loader::installation_snapshot(&input)?
    };
    let proof = proof_paths
        .map(|(receipt, bundle)| crate::provenance::Proof::capture(&snapshot, receipt, bundle))
        .transpose()?;
    let was_enabled = transaction.next.enabled.contains(&snapshot.id);
    if let Some((id, expected)) = replacement
        && (snapshot.id != id
            || !loader::digest(expected)
            || transaction.next.installed.get(id).map(String::as_str) != Some(expected))
    {
        return Err(LoadError::input(
            "input_drift",
            id,
            "replacement ID or expected old object differs",
        ));
    }
    if let Some(old) = transaction.next.installed.get(&snapshot.id) {
        if old != &snapshot.sha256 && replacement.is_none() {
            return Err(LoadError::input(
                "installation_conflict",
                &snapshot.id,
                "same ID has different installed content",
            ));
        }
        if old == &snapshot.sha256 {
            if let Some((proof, pins)) = proof {
                transaction
                    .next
                    .provenance
                    .insert(snapshot.id.clone(), proof);
                transaction.pin_inputs(pins);
            }
            transaction.next.consumed.insert(snapshot.sha256);
            return Ok(());
        }
    }
    if !transaction.next.installed.contains_key(&snapshot.id)
        && transaction.next.installed.len() >= 32
    {
        return Err(profile::failure("installed set exceeds 32 packages"));
    }
    let name = profile::temporary("object");
    let stage = transaction
        .objects
        .staging(&name)
        .map_err(|e| profile::failure(&e))?;
    let stage_identity = loader::identity(&stage.file).map_err(|e| profile::failure(&e))?;
    let result = (|| -> Result<(), LoadError> {
        write_staged_package(&stage, &snapshot.files).map_err(|e| profile::failure(&e))?;
        let staged = loader::stored_snapshot(&stage.path)?;
        if staged.sha256 != snapshot.sha256 || staged.id != snapshot.id {
            return Err(profile::failure(
                "staged package differs from owned snapshot",
            ));
        }
        #[cfg(windows)]
        drop(stage);
        if !transaction
            .objects
            .publish(&name, &snapshot.sha256)
            .map_err(|e| profile::failure(&e))?
        {
            let existing =
                loader::stored_snapshot(&transaction.objects.path.join(&snapshot.sha256))?;
            if existing.id != snapshot.id || existing.sha256 != snapshot.sha256 {
                return Err(profile::failure("CAS content/address mismatch"));
            }
            profile::discard(&transaction.objects, &name, stage_identity)
                .map_err(|e| profile::failure(&e))?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = profile::discard(&transaction.objects, &name, stage_identity);
    }
    result?;
    if !preview && stored.is_none() && proof.is_none() {
        transaction.install_notices.push(format!(
            "{} is unlisted. Its source is unverified. Native mods run with your user privileges.",
            snapshot.id
        ));
    }
    if !preview
        && let Some(notice) = crate::ext::security::installation_notice(
            &snapshot.id,
            &snapshot.manifest.contributions,
        )
    {
        transaction.install_notices.push(notice);
    }
    transaction.next.provenance.remove(&snapshot.id);
    if let Some((proof, pins)) = proof {
        transaction
            .next
            .provenance
            .insert(snapshot.id.clone(), proof);
        transaction.pin_inputs(pins);
    }
    if transaction.next.installation_order.is_empty() {
        transaction
            .next
            .installation_order
            .extend(transaction.next.installed.keys().cloned());
    }
    if !transaction.next.installed.contains_key(&snapshot.id) {
        transaction
            .next
            .installation_order
            .push(snapshot.id.clone());
    }
    transaction
        .next
        .installed
        .insert(snapshot.id.clone(), snapshot.sha256.clone());
    if replacement.is_none() || was_enabled {
        transaction.next.enabled.insert(snapshot.id);
    }
    transaction.next.consumed.insert(snapshot.sha256);
    Ok(())
}

impl super::Store<'_> {
    pub fn change(&self, command: Command<'_>) -> Result<Value, LoadError> {
        let super::OpenOptions {
            home,
            config: options,
        } = self.0;
        if let Command::Enable(id) = command
            && !profile::managed(home)?
        {
            if !crate::crash::enable(home, id)? {
                return Err(LoadError::input(
                    "installation",
                    id,
                    "no crash disablement for this mod",
                ));
            }
            return Ok(
                serde_json::json!({"enabled":id,"crash_disabled":false,"effective_at":"next_start"}),
            );
        }
        let host = crate::package::managed_identity()?;
        let mut transaction = Transaction::begin(home, host)?;
        match command {
            Command::Install(input) => ingest(&mut transaction, input, Ingest::default())?,
            Command::InstallVerified {
                package,
                receipt,
                bundle,
            } => ingest(
                &mut transaction,
                package,
                Ingest {
                    proof_paths: Some((receipt, bundle)),
                    ..Default::default()
                },
            )?,
            Command::ReplaceVerified {
                id,
                package,
                from,
                receipt,
                bundle,
            } => ingest(
                &mut transaction,
                package,
                Ingest {
                    replacement: Some((id, from)),
                    proof_paths: Some((receipt, bundle)),
                    preview: false,
                    stored: None,
                },
            )?,
            Command::Replace { id, package, from } => ingest(
                &mut transaction,
                package,
                Ingest {
                    replacement: Some((id, from)),
                    ..Default::default()
                },
            )?,
            Command::Enable(id) | Command::Disable(id) | Command::Remove(id) => {
                if !transaction.next.installed.contains_key(id) {
                    return Err(LoadError::input(
                        "installation",
                        id,
                        "Mod ID is not installed",
                    ));
                }
                match command {
                    Command::Enable(_) => {
                        transaction.next.enabled.insert(id.into());
                    }
                    Command::Disable(_) => {
                        transaction.next.enabled.remove(id);
                    }
                    Command::Remove(_) => {
                        transaction.next.enabled.remove(id);
                        transaction.next.installed.remove(id);
                        transaction
                            .next
                            .installation_order
                            .retain(|item| item != id);
                        transaction.next.provenance.remove(id);
                    }
                    _ => unreachable!(),
                }
            }
            Command::Scan => {
                let inbox = transaction.root.path.join("mods");
                let mut paths = Vec::new();
                for entry in
                    std::fs::read_dir(&inbox).map_err(|e| profile::failure(&e.to_string()))?
                {
                    let entry = entry.map_err(|e| profile::failure(&e.to_string()))?;
                    let name = entry.file_name();
                    let name = name
                        .to_str()
                        .ok_or_else(|| profile::failure("non-UTF8 inbox entry"))?;
                    if name.ends_with(".part")
                        || name.ends_with(".tmp")
                        || name.ends_with(".partial")
                    {
                        continue;
                    }
                    if paths.len() >= 32 {
                        return Err(profile::failure("inbox exceeds 32 complete entries"));
                    }
                    paths.push(entry.path());
                }
                paths.sort();
                // Check every complete input before touching the next set, including duplicate IDs.
                let mut seen = std::collections::BTreeSet::new();
                for input in paths {
                    let candidate = loader::installation_snapshot(&input)?;
                    if !seen.insert(candidate.id.clone()) {
                        return Err(LoadError::input(
                            "duplicate_mod",
                            &candidate.id,
                            "duplicate inbox Mod ID",
                        ));
                    }
                    if !transaction.next.consumed.contains(&candidate.sha256) {
                        ingest(&mut transaction, &input, Ingest::default())?;
                    }
                }
            }
        }
        let result = transaction.commit_mod(options, |_| Ok(()))?;
        if let Command::Enable(id) = command {
            crate::crash::enable(home, id)?;
        }
        Ok(result)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn stages_and_syncs_mod_files_with_native_directory_handles() {
        let parent = cm_test_support::TempHome::new().unwrap();
        let path = parent.path().join("install");
        let directory = Directory::create_home(&path).unwrap();
        let stage = directory.staging("pending").unwrap();
        let files = BTreeMap::from([
            ("mod.toml".into(), b"test manifest".to_vec()),
            ("resources/example.txt".into(), b"test resource".to_vec()),
        ]);
        write_staged_package(&stage, &files).unwrap();
        assert_eq!(
            std::fs::read(stage.path.join("mod.toml")).unwrap(),
            b"test manifest"
        );
        assert_eq!(
            std::fs::read(stage.path.join("resources").join("example.txt")).unwrap(),
            b"test resource"
        );
        drop(stage);
        drop(directory);
        std::fs::remove_dir_all(path).unwrap();
    }
}
