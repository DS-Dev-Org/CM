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

use sys::write_file;
pub(crate) use sys::{current_executable, executable_hash, random_bytes, sync_directory};

fn atomic_publish(
    directory: &Handle,
    temporary: &str,
    target: &str,
    expected: Option<Identity>,
) -> Result<bool, String> {
    fault::before_rename()?;
    let source = OsStr::new(temporary);
    let target = OsStr::new(target);
    sys::rename(directory, source, target, expected)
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
        sys::discard_file(self.directory, name, self.identity)
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if self.pending {
            let _ = self.remove();
        }
    }
}
