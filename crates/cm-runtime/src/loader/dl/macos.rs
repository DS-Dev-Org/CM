// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! dyld 只接触校验过的私有副本。每一代有单独的目录和文件名。
use crate::fs::{self, Directory};
use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
use std::ffi::CStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub(crate) struct Snapshot {
    directory: Directory,
    path: PathBuf,
    identity: fs::Identity,
}

impl Snapshot {
    fn create(
        directory: Directory,
        name: &str,
        bytes: &[u8],
        executable: bool,
    ) -> Result<Self, String> {
        use std::io::Write;
        let path = directory.path.join(name);
        let mut file = directory.create_output(name)?;
        let snapshot = Self {
            identity: fs::identity(&file)?,
            directory,
            path,
        };
        file.write_all(bytes).map_err(|e| e.to_string())?;
        let mode = if executable { 0o500 } else { 0o400 };
        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        snapshot.verify(bytes)?;
        Ok(snapshot)
    }

    fn verify(&self, bytes: &[u8]) -> Result<(), String> {
        self.directory.check()?;
        let (_, pin) = fs::read_input(&self.path, bytes.len() as u64)?;
        let current = fs::private_regular(&self.directory.file, self.path.file_name().unwrap())?;
        if fs::identity(&current)? != self.identity || pin.sha256() != fs::hash(bytes) {
            return Err("macOS snapshot identity or SHA-256 changed".into());
        }
        pin.revalidate()
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if self
            .directory
            .remove_entry(self.path.file_name().unwrap(), self.identity, false, false)
            .is_ok()
            && self.directory.check().is_ok()
        {
            let _ = std::fs::remove_dir(&self.directory.path);
        }
    }
}

pub(crate) fn sealed_named_snapshot(bytes: &[u8], name: &CStr) -> Result<Snapshot, String> {
    let (leaf, limit, executable) = match name.to_bytes() {
        b"cm-distribution-verifier" => ("gh", 128, true),
        b"cm-distribution-bundle" => ("bundle.jsonl", 2, false),
        _ => ("input", 64, false),
    };
    if bytes.len() > limit * 1024 * 1024 {
        return Err("snapshot exceeds size limit".into());
    }
    let path = std::env::temp_dir().join(crate::profile::temporary("distribution"));
    Snapshot::create(Directory::create_home(&path)?, leaf, bytes, executable)
}

pub(crate) fn snapshot_path(snapshot: &Snapshot) -> PathBuf {
    snapshot.path.clone()
}

pub(crate) fn load_entry(
    home: &Path,
    bytes: &[u8],
    _dependencies: &[String],
) -> Result<cm_abi::ModEntry, String> {
    let image = super::macho::native(bytes)?;
    let staging = Directory::open(home)?.child("snapshots")?;
    let name = crate::profile::temporary("native");
    let directory = staging.staging(&name)?;
    let snapshot = Snapshot::create(directory, &format!("{name}.dylib"), image, false)?;
    let library = unsafe { Library::open(Some(&snapshot.path), RTLD_LOCAL | RTLD_NOW) }
        .map_err(|e| e.to_string())?;
    // 入口和构造函数可以保存指向原映射的指针。保留映射，立即清理私有副本。
    let library = Box::leak(Box::new(library));
    drop(snapshot);
    unsafe { library.get::<cm_abi::ModEntry>(b"cm_mod_entry\0") }
        .map(|entry| *entry)
        .map_err(|e| e.to_string())
}

pub(crate) fn encode_path(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_verified_snapshots_detect_substitution_and_clean_up() {
        let a = sealed_named_snapshot(b"first", c"cm-distribution-bundle").unwrap();
        let b = sealed_named_snapshot(b"first", c"cm-distribution-bundle").unwrap();
        assert_ne!(a.path, b.path);
        assert_eq!(a.path.extension().unwrap(), "jsonl");
        let old_path = a.path.clone();
        drop(a);
        assert!(!old_path.exists());
        b.verify(b"first").unwrap();
        assert!(b.verify(b"other").is_err());
        let original = b.path.with_extension("old");
        std::fs::rename(&b.path, &original).unwrap();
        std::fs::write(&b.path, b"first").unwrap();
        assert!(b.verify(b"first").is_err());
        std::fs::remove_file(&b.path).unwrap();
        std::fs::rename(original, &b.path).unwrap();
    }
}
