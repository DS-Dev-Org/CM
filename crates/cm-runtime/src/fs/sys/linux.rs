// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::ffi::{CString, OsStr, OsString};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::{Identity, Information, PrivateMetadata};
use crate::fs::Directory;

pub(crate) use std::fs::File as Handle;

pub(crate) fn check_private_directory(file: &Handle) -> Result<(), String> {
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
        return Err("managed directory must be owned by this user and private (0700)".into());
    }
    Ok(())
}

pub(crate) fn adopt_private_directory(file: &Handle) -> Result<(), String> {
    if file.metadata().map_err(|error| error.to_string())?.uid() != unsafe { libc::geteuid() }
        || unsafe { libc::fchmod(file.as_raw_fd(), 0o700) } != 0
    {
        return Err("cannot own private CM home".into());
    }
    Ok(())
}

impl Directory {
    pub(crate) fn create_home(path: &Path) -> Result<Self, String> {
        let parent = open_directory(path.parent().ok_or("missing home parent")?)?;
        let name = component(path.file_name().ok_or("missing home name")?)?;
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        parent.sync_all().map_err(|error| error.to_string())?;
        Self::open(path)
    }

    pub(crate) fn child_mode(&self, name: &str, create_only: bool) -> Result<Self, String> {
        let name_c = CString::new(name).map_err(|e| e.to_string())?;
        if unsafe { libc::mkdirat(self.file.as_raw_fd(), name_c.as_ptr(), 0o700) } != 0
            && (create_only
                || std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists)
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let file = crate::fs::open_at(&self.file, OsStr::new(name), true)?;
        let result = Self {
            file,
            path: self.path.join(name),
        };
        result.check()?;
        self.file.sync_all().map_err(|e| e.to_string())?;
        Ok(result)
    }

    pub(crate) fn writer_file(&self, create: bool) -> Result<Handle, String> {
        open_lock(&self.file, OsStr::new(".cm-write.lock"), create).map_err(|e| e.to_string())
    }

    pub(crate) fn create_output(&self, name: &str) -> Result<Handle, String> {
        self.check()?;
        let name = component(OsStr::new(name))?;
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(unsafe { Handle::from_raw_fd(fd) })
    }

    pub(crate) fn remove_entry(
        &self,
        name: &OsStr,
        expected: Identity,
        directory: bool,
        _snapshot: bool,
    ) -> Result<(), String> {
        self.check()?;
        if !directory {
            discard_file(&self.file, name, expected)?;
        } else {
            if super::identity(&open_at(&self.file, name, true)?)? != expected {
                return Err("state directory replaced".into());
            }
            let name = component(name)?;
            if unsafe { libc::unlinkat(self.file.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) }
                != 0
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        self.sync()
    }
}

pub(crate) fn open_lock(parent: &Handle, name: &OsStr, create: bool) -> std::io::Result<Handle> {
    let name = component(name).map_err(std::io::Error::other)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR
                | libc::O_NONBLOCK
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | if create { libc::O_CREAT } else { 0 },
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let file = unsafe { Handle::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o7077 != 0
    {
        return Err(std::io::Error::other("unsafe private lock"));
    }
    Ok(file)
}

pub(crate) fn copy_metadata(dst: &Handle, src: &Handle) -> Result<(), String> {
    let mode = private_metadata(src)
        .map_err(|e| e.to_string())?
        .record_mode();
    if unsafe { libc::fchmod(dst.as_raw_fd(), mode) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    dst.sync_all().map_err(|e| e.to_string())
}

pub(crate) fn reflink(src: &Handle, dst: &Handle, _size: u64) -> bool {
    // Linux UAPI _IOW(0x94, 9, int), identical on the two supported GNU targets.
    const FICLONE: libc::c_ulong = 0x4004_9409;
    unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE, src.as_raw_fd()) == 0 }
}

/// Removes only this operation's private, never-published staging tree.
pub(crate) fn discard(
    parent: &Directory,
    name: &str,
    expected: crate::fs::Identity,
) -> Result<(), String> {
    let c_name = CString::new(name).map_err(|e| e.to_string())?;
    let file = crate::fs::open_at(&parent.file, OsStr::new(name), true)?;
    if crate::fs::identity(&file)? != expected {
        return Err("staging directory identity changed".into());
    }
    for entry in crate::fs::entries(&file)? {
        let entry_name = entry?;
        let directory = crate::fs::open_at(&file, &entry_name, true);
        let leaf = CString::new(entry_name.as_bytes()).map_err(|e| e.to_string())?;
        if let Ok(directory) = directory {
            let expected = crate::fs::identity(&directory)?;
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
    if crate::fs::identity(&crate::fs::open_at(&parent.file, OsStr::new(name), true)?)? != expected
    {
        return Err("staging directory identity changed".into());
    }
    if unsafe { libc::unlinkat(parent.file.as_raw_fd(), c_name.as_ptr(), libc::AT_REMOVEDIR) } != 0
    {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

pub(super) fn component(name: &OsStr) -> Result<CString, String> {
    if Path::new(name).file_name() != Some(name) {
        return Err("expected a single file name".into());
    }
    CString::new(name.as_bytes()).map_err(|e| e.to_string())
}

pub(crate) fn open_at(parent: &Handle, name: &OsStr, directory: bool) -> Result<Handle, String> {
    let name = component(name)?;
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NONBLOCK
        | libc::O_NOFOLLOW
        | if directory { libc::O_DIRECTORY } else { 0 };
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(unsafe { Handle::from_raw_fd(fd) })
}

pub(crate) fn open_directory(path: &Path) -> Result<Handle, String> {
    use std::path::Component;

    if !path.is_absolute() {
        return Err("managed path must be absolute".into());
    }
    let mut directory = Handle::open("/").map_err(|e| e.to_string())?;
    for part in path.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => directory = open_at(&directory, name, true)?,
            _ => return Err("managed path must have only normal components".into()),
        }
    }
    Ok(directory)
}

pub(crate) fn information(file: &Handle) -> Result<Information, String> {
    file.metadata()
        .map(|metadata| stats(&metadata))
        .map_err(|e| e.to_string())
}

fn stats(metadata: &std::fs::Metadata) -> Information {
    Information {
        identity: (metadata.dev(), metadata.ino()),
        size: metadata.len(),
        modified: (metadata.mtime(), metadata.mtime_nsec()),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
        regular: metadata.is_file(),
        links: metadata.nlink(),
    }
}

pub(crate) fn private_metadata(file: &Handle) -> std::io::Result<PrivateMetadata> {
    let metadata = file.metadata()?;
    Ok(PrivateMetadata {
        information: stats(&metadata),
        owner: metadata.uid(),
        mode: metadata.mode(),
    })
}

pub(crate) fn private_regular(parent: &Handle, name: &OsStr) -> Result<Handle, String> {
    let file = snapshot_file(parent, name)?;
    if information(&file)?.links != 1 {
        return Err("state must be a private regular file with one link".into());
    }
    Ok(file)
}

pub(crate) fn snapshot_file(parent: &Handle, name: &OsStr) -> Result<Handle, String> {
    let file = open_at(parent, name, false)?;
    let metadata = private_metadata(&file).map_err(|e| e.to_string())?;
    if !metadata.information.regular
        || metadata.owner != unsafe { libc::geteuid() }
        || metadata.mode & 0o7077 != 0
    {
        return Err("state must be a private regular file with one link".into());
    }
    Ok(file)
}

pub(crate) fn try_lock(file: &Handle, exclusive: bool) -> std::io::Result<()> {
    let kind = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    if unsafe { libc::flock(file.as_raw_fd(), kind | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn rename(
    directory: &Handle,
    source: &OsStr,
    target: &OsStr,
    expected: Option<Identity>,
) -> Result<bool, String> {
    let from = component(source)?;
    let to = component(target)?;
    if let Some(expected) = expected
        && super::identity(&open_at(directory, target, false)?)? != expected
    {
        return Err("publication target identity changed".into());
    }
    let flags = if expected.is_none() {
        libc::RENAME_NOREPLACE
    } else {
        0
    };
    let fd = directory.as_raw_fd();
    if unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), flags) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if expected.is_none() && error.kind() == std::io::ErrorKind::AlreadyExists {
        Ok(false)
    } else {
        Err(error.to_string())
    }
}

pub(crate) fn write_file(directory: &Handle, name: &OsStr, bytes: &[u8]) -> Result<(), String> {
    let name = component(name)?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let mut file = unsafe { Handle::from_raw_fd(fd) };
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
        return Err(error.to_string());
    }
    Ok(())
}

pub(crate) fn discard_file(
    directory: &Handle,
    name: &OsStr,
    expected: Identity,
) -> Result<(), String> {
    let file = open_at(directory, name, false)?;
    let information = information(&file)?;
    if !information.regular || information.identity != expected {
        return Err("staged file identity changed".into());
    }
    let name = component(name)?;
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

pub(crate) fn entries(
    file: &Handle,
) -> Result<impl Iterator<Item = Result<OsString, String>>, String> {
    let entries = rustix::fs::Dir::read_from(file).map_err(|error| error.to_string())?;
    Ok(entries.filter_map(|entry| match entry {
        Ok(entry) if matches!(entry.file_name().to_bytes(), b"." | b"..") => None,
        Ok(entry) => Some(Ok(OsString::from_vec(
            entry.file_name().to_bytes().to_vec(),
        ))),
        Err(error) => Some(Err(error.to_string())),
    }))
}

pub(crate) fn entry_is_dir(file: &Handle, name: &OsStr) -> Result<bool, String> {
    use rustix::fs::{AtFlags, FileType, statat};
    let name = component(name)?;
    let metadata =
        statat(file, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW).map_err(|e| e.to_string())?;
    match FileType::from_raw_mode(metadata.st_mode) {
        FileType::Directory => Ok(true),
        FileType::RegularFile => Ok(false),
        _ => Err("links and special files are forbidden".into()),
    }
}
