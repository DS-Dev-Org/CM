// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! A reproducibility record, never executable input or a substitute for prepare/commit.
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use serde::Serialize;

use crate::LoadError;
use crate::fs;
use crate::runtime_plan::{PreparedPlan, RuntimePlan};

const LIMIT: u64 = 4 * 1024 * 1024;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize)]
struct RuntimeLock<'a> {
    schema_version: u32,
    domain: &'static str,
    plan: &'a RuntimePlan,
}

pub fn canonical(plan: &RuntimePlan) -> Vec<u8> {
    let value = serde_json::to_value(RuntimeLock {
        schema_version: 1,
        domain: "cm.mod-lock.v1",
        plan,
    })
    .expect("lock serializes");
    crate::config::json_bytes(&value)
}

fn failure(message: &str) -> LoadError {
    LoadError::input("mod_lock", "", message)
}

pub fn check(home: &Path, plan: &RuntimePlan) -> Result<(), LoadError> {
    let (bytes, _) = fs::read_input(&home.join("mod.lock"), LIMIT)
        .map_err(|_| failure("mod.lock: missing or unsafe file"))?;
    // Only canonical records match: duplicate/unknown fields, schemas and stale inputs all fail.
    if bytes != canonical(plan) {
        return Err(failure(
            "mod.lock: stale or noncanonical; regenerate explicitly with cm lock",
        ));
    }
    Ok(())
}

pub(crate) fn present(home: &Path) -> Result<bool, LoadError> {
    match std::fs::symlink_metadata(home.join("mod.lock")) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(failure("mod.lock: cannot inspect file")),
    }
}

pub fn write(home: &Path, prepared: &PreparedPlan) -> Result<(), LoadError> {
    let directory =
        fs::open_directory(home).map_err(|_| failure("mod.lock: unsafe profile directory"))?;
    #[cfg(windows)]
    directory
        .check_private()
        .map_err(|_| failure("mod.lock: unsafe profile directory"))?;
    let before =
        fs::identity(&directory).map_err(|_| failure("mod.lock: cannot inspect profile"))?;
    let old = if present(home)? {
        Some(
            fs::read_input(&home.join("mod.lock"), LIMIT)
                .map_err(|_| failure("mod.lock: existing file is unsafe"))?
                .1,
        )
    } else {
        None
    };
    let bytes = canonical(prepared.plan());
    if bytes.len() as u64 > LIMIT {
        return Err(failure("mod.lock: byte limit"));
    }
    let name = format!(
        ".mod.lock.{}.{}.tmp",
        std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)
    );
    let mut staged = fs::StagedFile::write(&directory, &name, &bytes)
        .map_err(|_| failure("mod.lock: cannot stage temporary file"))?;
    prepared.revalidate()?;
    let current = fs::open_directory(home)
        .and_then(|file| fs::identity(&file))
        .map_err(|_| failure("mod.lock: profile changed"))?;
    if before != current {
        return Err(failure("mod.lock: profile changed"));
    }
    if let Some(old) = &old {
        old.revalidate()
            .map_err(|_| failure("mod.lock: existing lock changed"))?;
    }
    if !staged
        .publish("mod.lock", old.as_ref().map(fs::Pin::identity))
        .map_err(|error| failure(&error))?
    {
        return Err(failure("mod.lock: concurrent lock appeared"));
    }
    fs::sync_directory(&directory).map_err(|error| failure(&format!("committed: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_drift_preserves_old_lock_and_removes_temporary_file() {
        crate::host::bind_fixture();
        let parent = cm_test_support::TempHome::new().unwrap();
        let home = parent.path().join("lock-drift");
        #[cfg(not(windows))]
        std::fs::create_dir(&home).unwrap();
        #[cfg(windows)]
        crate::profile::Directory::create_home(&home).unwrap();
        let selected = home.join("cm-runtime.toml");
        std::fs::write(&selected, "format_version = 2\nenabled = []\n").unwrap();
        let prepared = crate::runtime_plan::prepare(&home).unwrap();
        write(&home, &prepared).unwrap();
        let original = std::fs::read(home.join("mod.lock")).unwrap();
        check(&home, prepared.plan()).unwrap();
        std::fs::write(&selected, "format_version = 2\nenabled = []\n# drift\n").unwrap();
        assert!(write(&home, &prepared).is_err());
        assert_eq!(std::fs::read(home.join("mod.lock")).unwrap(), original);
        assert!(std::fs::read_dir(&home).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
        std::fs::remove_file(home.join("mod.lock")).unwrap();
        std::fs::remove_file(selected).unwrap();
        std::fs::remove_dir(home).unwrap();
    }
}
