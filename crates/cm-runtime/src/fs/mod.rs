// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod directory;
pub(crate) mod fault;
mod input;
mod sys;

pub(crate) use directory::Directory;
pub(crate) use input::{MetadataStamp, Pin, hash, read_input};
pub(crate) use sys::{
    Handle, Identity, Inode, PrivateMetadata, adopt_private_directory, discard, entries,
    entry_is_dir, identity, information, open_at, open_directory, private_metadata,
    private_regular, try_lock,
};
#[cfg(windows)]
pub(crate) use sys::{Information, open_lock};

use std::ffi::OsStr;

pub(crate) fn sync_directory(directory: &Handle) -> Result<(), String> {
    #[cfg(not(windows))]
    return directory.sync_all().map_err(|error| error.to_string());
    #[cfg(windows)]
    directory.sync_private_directory()
}

fn write_file(directory: &Handle, name: &OsStr, bytes: &[u8]) -> Result<(), String> {
    #[cfg(not(windows))]
    return sys::write_file(directory, name, bytes);
    #[cfg(windows)]
    directory.create_file(name, bytes)
}

fn atomic_publish(
    directory: &Handle,
    temporary: &str,
    target: &str,
    expected: Option<Identity>,
) -> Result<bool, String> {
    fault::before_rename()?;
    let source = OsStr::new(temporary);
    let target = OsStr::new(target);
    #[cfg(not(windows))]
    return sys::rename(directory, source, target, expected);
    #[cfg(windows)]
    directory.rename(source, target, expected)
}

pub(crate) struct StagedFile<'a> {
    directory: &'a Handle,
    name: &'a str,
    identity: Identity,
    pending: bool,
}

impl<'a> StagedFile<'a> {
    pub(crate) fn write(
        directory: &'a Handle,
        name: &'a str,
        bytes: &[u8],
    ) -> Result<Self, String> {
        let component = OsStr::new(name);
        write_file(directory, component, bytes)?;
        let identity = identity(&open_at(directory, component, false)?)?;
        Ok(Self {
            directory,
            name,
            identity,
            pending: true,
        })
    }

    pub(crate) fn publish(
        &mut self,
        target: &str,
        expected: Option<Identity>,
    ) -> Result<bool, String> {
        let source = open_at(self.directory, OsStr::new(self.name), false)?;
        if identity(&source)? != self.identity {
            return Err("staged file identity changed".into());
        }
        drop(source);
        let result = atomic_publish(self.directory, self.name, target, expected);
        if matches!(result, Ok(true))
            || result
                .as_ref()
                .is_err_and(|error| error.starts_with("committed:"))
        {
            self.pending = false;
        }
        result
    }

    pub(crate) fn discard(mut self) -> Result<(), String> {
        self.pending = false;
        self.remove()
    }

    fn remove(&self) -> Result<(), String> {
        let name = OsStr::new(self.name);
        #[cfg(not(windows))]
        return sys::discard_file(self.directory, name, self.identity);
        #[cfg(windows)]
        self.directory.remove(name, self.identity, false)
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if self.pending {
            let _ = self.remove();
        }
    }
}
