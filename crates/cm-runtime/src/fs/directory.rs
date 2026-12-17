// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super as fs;

pub(crate) struct Directory {
    pub file: fs::Handle,
    pub path: PathBuf,
}

impl Directory {
    pub(crate) fn sync(&self) -> Result<(), String> {
        fs::sync_directory(&self.file)
    }

    pub(crate) fn publish(&self, temporary: &str, target: &str) -> Result<bool, String> {
        self.check()?;
        let published = fs::atomic_publish(&self.file, temporary, target, None)?;
        if published {
            self.sync()
                .and_then(|()| self.check())
                .map_err(|error| format!("committed: namespace publication completed; {error}"))?;
        } else {
            self.check()?;
        }
        Ok(published)
    }

    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        let file = fs::open_directory(path)?;
        fs::sys::check_private_directory(&file)?;
        Ok(Self {
            file,
            path: path.into(),
        })
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        let current = fs::open_directory(&self.path)?;
        if fs::identity(&self.file)? != fs::identity(&current)? {
            return Err("managed directory identity/ownership changed".into());
        }
        fs::sys::check_private_directory(&self.file)?;
        fs::sys::check_private_directory(&current)
    }

    pub(crate) fn child(&self, name: &str) -> Result<Self, String> {
        self.child_mode(name, false)
    }

    pub(crate) fn staging(&self, name: &str) -> Result<Self, String> {
        self.child_mode(name, true)
    }

    pub(crate) fn create_file(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        self.check()?;
        fs::write_file(&self.file, OsStr::new(name), bytes)
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use crate::fs::discard;
    use std::os::unix::fs::DirBuilderExt;

    #[test]
    fn enumerating_twice_preserves_directory_position_and_conflicting_publish() {
        let temp = cm_test_support::TempHome::new().unwrap();
        let root = Directory::open(&temp.path().join("mods")).unwrap();
        root.create_file("target", b"original").unwrap();
        root.create_file("source", b"new").unwrap();
        assert!(!root.publish("source", "target").unwrap());
        assert_eq!(
            std::fs::read(root.path.join("target")).unwrap(),
            b"original"
        );
        for _ in 0..2 {
            let mut names = fs::entries(&root.file)
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            names.sort();
            assert_eq!(names, ["source", "target"]);
        }
    }

    #[test]
    fn staging_cleanup_preserves_a_replacement_directory() {
        let path = std::env::temp_dir().join(crate::profile::temporary("directory-test"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        let root = Directory::open(&path).unwrap();
        let stage = root.staging("stage").unwrap();
        stage
            .child("nested")
            .unwrap()
            .create_file("value", b"owned")
            .unwrap();
        let original = fs::identity(&stage.file).unwrap();
        assert!(root.staging("stage").is_err());
        drop(stage);
        std::fs::rename(path.join("stage"), path.join("saved")).unwrap();
        let replacement = root.staging("stage").unwrap();
        replacement.create_file("value", b"keep").unwrap();
        let replaced = fs::identity(&replacement.file).unwrap();
        drop(replacement);
        assert_ne!(original, replaced);
        assert!(discard(&root, "stage", original).is_err());
        assert_eq!(std::fs::read(path.join("stage/value")).unwrap(), b"keep");
        assert_eq!(
            std::fs::read(path.join("saved/nested/value")).unwrap(),
            b"owned"
        );
        discard(&root, "stage", replaced).unwrap();
        discard(&root, "saved", original).unwrap();
        assert!(std::fs::read_dir(&path).unwrap().next().is_none());
        drop(root);
        std::fs::remove_dir(path).unwrap();
    }
}

#[cfg(test)]
#[test]
fn atomic_publication_keeps_existing_targets_and_checks_replacements() {
    let scratch = cm_test_support::TempHome::new().unwrap();
    #[cfg(not(windows))]
    let path = scratch.path().join("publication");
    #[cfg(windows)]
    let path = {
        let canonical = std::fs::canonicalize(scratch.path()).unwrap();
        let native = canonical.to_str().unwrap();
        Path::new(native.strip_prefix(r"\\?\").unwrap_or(native)).join("publication")
    };
    #[cfg(windows)]
    let directory = Directory::create_home(&path).unwrap();
    #[cfg(not(windows))]
    let directory = {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Directory::open(&path).unwrap()
    };
    directory.create_file("staging", b"new").unwrap();
    directory.create_file("live", b"old").unwrap();
    directory.create_file("first", b"one").unwrap();
    directory.create_file("second", b"two").unwrap();
    fs::fault::fail_before_rename(std::num::NonZeroUsize::new(2).unwrap(), || {
        assert!(directory.publish("first", "committed").unwrap());
        assert!(
            directory
                .publish("second", "not-committed")
                .unwrap_err()
                .contains("injected pre-rename")
        );
    });
    assert_eq!(std::fs::read(path.join("committed")).unwrap(), b"one");
    assert_eq!(std::fs::read(path.join("second")).unwrap(), b"two");
    assert!(!path.join("not-committed").exists());
    let live = path.join("live");
    let previous =
        fs::identity(&fs::open_at(&directory.file, OsStr::new("live"), false).unwrap()).unwrap();
    let staged =
        fs::identity(&fs::open_at(&directory.file, OsStr::new("staging"), false).unwrap()).unwrap();
    assert!(!fs::atomic_publish(&directory.file, "staging", "live", None).unwrap());
    assert!(fs::atomic_publish(&directory.file, "staging", "live", Some(staged)).is_err());
    assert_eq!(std::fs::read(&live).unwrap(), b"old");
    assert!(fs::atomic_publish(&directory.file, "staging", "live", Some(previous)).unwrap());
    assert_eq!(std::fs::read(&live).unwrap(), b"new");
    assert!(!path.join("staging").exists());
}
