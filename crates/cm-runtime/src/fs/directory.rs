// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[cfg(not(windows))]
use std::ffi::CString;
use std::ffi::OsStr;
#[cfg(not(windows))]
use std::fs::File;
#[cfg(not(windows))]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(not(windows))]
use std::os::unix::ffi::OsStrExt;
#[cfg(not(windows))]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super as fs;

pub(crate) struct Directory {
    pub file: fs::Handle,
    pub path: PathBuf,
}

impl Directory {
    #[cfg(windows)]
    pub(crate) fn snapshots() -> Result<Self, String> {
        let file = fs::Handle::snapshot_root()?;
        let path = file.path().to_owned();
        Ok(Self { file, path })
    }

    #[cfg(windows)]
    pub(crate) fn run_snapshot_child(
        &self,
        name: &str,
        command: &mut std::process::Command,
    ) -> Result<std::process::ExitStatus, String> {
        let stage = self.staging(name)?;
        let expected = fs::identity(&stage.file)?;
        let path = stage.path.clone();
        drop(stage);
        let stage = Self::open(&path)?;
        if fs::identity(&stage.file)? != expected {
            return Err("snapshot staging identity changed before launch".into());
        }
        let status = command.env("CM_WINDOWS_SNAPSHOT_ROOT", &path).status();
        drop(stage);
        discard(self, name, expected).map_err(|error| {
            format!(
                "snapshot cleanup failed; retained {}: {error}",
                path.display()
            )
        })?;
        status.map_err(|error| format!("snapshot child launch failed: {error}"))
    }

    pub(crate) fn sync(&self) -> Result<(), String> {
        fs::sync_directory(&self.file)
    }

    #[cfg(windows)]
    pub(crate) fn create_home(path: &Path) -> Result<Self, String> {
        let parent = fs::open_directory(path.parent().ok_or("missing home parent")?)?;
        let file = parent.create_home(path.file_name().ok_or("missing home name")?)?;
        let result = Self {
            file,
            path: path.into(),
        };
        result
            .check()
            .map_err(|error| format!("committed: private home created; {error}"))?;
        Ok(result)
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
        #[cfg(not(windows))]
        {
            let metadata = file.metadata().map_err(|e| e.to_string())?;
            if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
                return Err(
                    "managed directory must be owned by this user and private (0700)".into(),
                );
            }
        }
        #[cfg(windows)]
        file.check_private()?;
        Ok(Self {
            file,
            path: path.into(),
        })
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        let current = fs::open_directory(&self.path)?;
        #[cfg(not(windows))]
        {
            let old = self.file.metadata().map_err(|e| e.to_string())?;
            let now = current.metadata().map_err(|e| e.to_string())?;
            if (old.dev(), old.ino()) != (now.dev(), now.ino())
                || now.uid() != unsafe { libc::geteuid() }
                || now.mode() & 0o077 != 0
            {
                return Err("managed directory identity/ownership changed".into());
            }
        }
        #[cfg(windows)]
        {
            if self.file.identity()? != current.identity()? {
                return Err("managed directory identity/ownership changed".into());
            }
            self.file.check_private()?;
            current.check_private()?;
        }
        Ok(())
    }

    pub(crate) fn child(&self, name: &str) -> Result<Self, String> {
        self.child_mode(name, false)
    }

    pub(crate) fn staging(&self, name: &str) -> Result<Self, String> {
        self.child_mode(name, true)
    }

    #[cfg(not(windows))]
    fn child_mode(&self, name: &str, create_only: bool) -> Result<Self, String> {
        let name_c = CString::new(name).map_err(|e| e.to_string())?;
        if unsafe { libc::mkdirat(self.file.as_raw_fd(), name_c.as_ptr(), 0o700) } != 0
            && (create_only
                || std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists)
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let file = fs::open_at(&self.file, OsStr::new(name), true)?;
        let result = Self {
            file,
            path: self.path.join(name),
        };
        result.check()?;
        self.file.sync_all().map_err(|e| e.to_string())?;
        Ok(result)
    }

    #[cfg(windows)]
    fn child_mode(&self, name: &str, create_only: bool) -> Result<Self, String> {
        self.check()?;
        let result = Self {
            file: self.file.create_directory(OsStr::new(name), create_only)?,
            path: self.path.join(name),
        };
        result.check()?;
        self.file.sync_private_directory()?;
        self.check()?;
        Ok(result)
    }

    #[cfg(windows)]
    // The caller must flush, revalidate, and discard its staging tree on failure.
    pub(crate) fn create_output(&self, name: &str) -> Result<fs::Handle, String> {
        self.check()?;
        self.file.create_output(OsStr::new(name))
    }

    pub(crate) fn create_file(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        #[cfg(windows)]
        self.check()?;
        fs::write_file(&self.file, OsStr::new(name), bytes)
    }

    #[cfg(not(windows))]
    pub(crate) fn writer_file(&self, create: bool) -> Result<fs::Handle, String> {
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                c".cm-write.lock".as_ptr(),
                libc::O_RDWR
                    | libc::O_NONBLOCK
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | if create { libc::O_CREAT } else { 0 },
                0o600,
            )
        };
        if fd < 0 {
            return Err("profile write lock is absent or unsafe".into());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err("profile write lock is busy or unsafe".into());
        }
        Ok(file)
    }

    #[cfg(windows)]
    pub(crate) fn writer_file(&self, create: bool) -> Result<fs::Handle, String> {
        self.check()?;
        fs::open_lock(&self.file, OsStr::new(".cm-write.lock"), create)
            .map_err(|error| error.to_string())
    }

    #[cfg(windows)]
    pub(crate) fn remove(
        &self,
        name: &OsStr,
        expected: fs::Identity,
        directory: bool,
    ) -> Result<(), String> {
        self.check()?;
        self.file.remove(name, expected, directory)?;
        self.file
            .sync_private_directory()
            .and_then(|()| self.check())
            .map_err(|error| format!("committed: private removal completed; {error}"))
    }
}

/// Removes only this operation's private, never-published staging tree.
#[cfg(not(windows))]
pub(crate) fn discard(
    parent: &Directory,
    name: &str,
    expected: fs::Identity,
) -> Result<(), String> {
    let c_name = CString::new(name).map_err(|e| e.to_string())?;
    let file = fs::open_at(&parent.file, OsStr::new(name), true)?;
    if fs::identity(&file)? != expected {
        return Err("staging directory identity changed".into());
    }
    for entry in fs::entries(&file)? {
        let entry_name = entry?;
        let directory = fs::open_at(&file, &entry_name, true);
        let leaf = CString::new(entry_name.as_bytes()).map_err(|e| e.to_string())?;
        if let Ok(directory) = directory {
            let expected = fs::identity(&directory)?;
            let child = Directory {
                file: file.try_clone().map_err(|e| e.to_string())?,
                path: parent.path.join(name),
            };
            discard(
                &child,
                entry_name.to_str().ok_or("non-UTF8 staging name")?,
                expected,
            )?;
        } else if unsafe { libc::unlinkat(file.as_raw_fd(), leaf.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    if fs::identity(&fs::open_at(&parent.file, OsStr::new(name), true)?)? != expected {
        return Err("staging directory identity changed".into());
    }
    if unsafe { libc::unlinkat(parent.file.as_raw_fd(), c_name.as_ptr(), libc::AT_REMOVEDIR) } != 0
    {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn discard(
    parent: &Directory,
    name: &str,
    expected: fs::Identity,
) -> Result<(), String> {
    parent.check()?;
    let file = fs::open_at(&parent.file, OsStr::new(name), true)?;
    if fs::identity(&file)? != expected {
        return Err("staging directory identity changed".into());
    }
    let stage = Directory {
        file,
        path: parent.path.join(name),
    };
    stage.check()?;
    let names = fs::entries(&stage.file)?.collect::<Result<Vec<_>, _>>()?;
    for name in names {
        if let Ok(file) = fs::open_at(&stage.file, &name, true) {
            file.check_private()?;
            let expected = fs::identity(&file)?;
            drop(file);
            discard(
                &stage,
                name.to_str().ok_or("non-UTF8 staging name")?,
                expected,
            )?;
        } else {
            let file = fs::open_at(&stage.file, &name, false)?;
            file.check_private()?;
            let expected = fs::identity(&file)?;
            drop(file);
            stage.remove(&name, expected, false)?;
        }
    }
    stage.check()?;
    drop(stage);
    parent.remove(OsStr::new(name), expected, true)
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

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
