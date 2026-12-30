// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod directory;
pub(crate) mod fault;
mod input;
mod sys;

pub(crate) use directory::Directory;
pub(crate) use input::{Content, MetadataStamp, Pin, hash, read_input};
#[cfg(windows)]
pub(crate) use sys::Information;
#[cfg(target_env = "musl")]
pub use sys::MUSL_LOADER;
pub(crate) use sys::keyring;
pub(crate) use sys::{
    Handle, Identity, Inode, PrivateMetadata, adopt_private_directory, copy_metadata, discard,
    entries, entry_is_dir, identity, information, open_at, open_directory, open_lock,
    private_metadata, private_regular, reflink, snapshot_file, try_lock,
};

use std::ffi::OsStr;

#[cfg(feature = "shared-host")]
pub(crate) use sys::worker_command;
use sys::write_file;
pub(crate) use sys::{current_executable, executable_hash, random_bytes, sync_directory};

/// 仅由状态层在两个核验过的快照目录之间调用。目标必须不存在。
pub(crate) fn link_snapshot(
    from: &Directory,
    to: &Directory,
    name: &str,
    id: Identity,
) -> Result<bool, String> {
    from.check()?;
    to.check()?;
    let name = OsStr::new(name);
    if identity(&snapshot_file(&from.file, name)?)? != id {
        return Err("checkpoint source changed".into());
    }
    if std::fs::hard_link(from.path.join(name), to.path.join(name)).is_err() {
        return Ok(false);
    }
    if identity(&snapshot_file(&to.file, name)?)? != id {
        return Err("linked checkpoint was replaced".into());
    }
    from.check()?;
    to.sync()?;
    Ok(true)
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
