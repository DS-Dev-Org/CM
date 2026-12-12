// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::ffi::{CString, OsStr, OsString};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use super::{Identity, Information};

pub(crate) use std::fs::File as Handle;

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
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata().map_err(|e| e.to_string())?;
    Ok(Information {
        identity: (metadata.dev(), metadata.ino()),
        size: metadata.len(),
        modified: (metadata.mtime(), metadata.mtime_nsec()),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
        regular: metadata.is_file(),
        links: metadata.nlink(),
    })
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
