// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[cfg(target_env = "musl")]
pub const MUSL_LOADER: &str = if cfg!(target_arch = "aarch64") {
    "ld-musl-aarch64.so.1"
} else {
    "ld-musl-x86_64.so.1"
};

pub(crate) mod keyring;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use platform::reflink;
mod process;
#[cfg(feature = "shared-host")]
pub(crate) use process::worker_command;
pub(crate) use process::{current_executable, executable_hash, random_bytes};
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
pub(crate) use unix::{
    Handle, adopt_private_directory, check_private_directory, copy_metadata, discard, entries,
    entry_is_dir, information, open_at, open_directory, open_lock, private_metadata,
    private_regular, snapshot_file, try_lock,
};
#[cfg(not(windows))]
pub(super) use unix::{discard_file, rename, write_file};
#[cfg(windows)]
pub(crate) use windows::{
    Handle, adopt_private_directory, check_private_directory, copy_metadata, discard, entries,
    entry_is_dir, information, open_at, open_directory, open_lock, private_metadata,
    private_regular, reflink, snapshot_file, try_lock,
};

#[cfg(not(windows))]
pub(crate) type Inode = u64;
#[cfg(windows)]
pub(crate) type Inode = [u8; 16];
pub(crate) type Identity = (u64, Inode);

#[cfg(not(windows))]
pub(crate) fn sync_directory(directory: &Handle) -> Result<(), String> {
    directory.sync_all().map_err(|error| error.to_string())
}
#[cfg(windows)]
pub(crate) fn sync_directory(directory: &Handle) -> Result<(), String> {
    directory.sync_private_directory()
}
#[cfg(windows)]
pub(super) fn write_file(
    directory: &Handle,
    name: &std::ffi::OsStr,
    bytes: &[u8],
) -> Result<(), String> {
    directory.create_file(name, bytes)
}
#[cfg(windows)]
pub(super) fn rename(
    directory: &Handle,
    source: &std::ffi::OsStr,
    target: &std::ffi::OsStr,
    expected: Option<Identity>,
) -> Result<bool, String> {
    directory.rename(source, target, expected)
}
#[cfg(windows)]
pub(super) fn discard_file(
    directory: &Handle,
    name: &std::ffi::OsStr,
    expected: Identity,
) -> Result<(), String> {
    directory.remove(name, expected, false)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Information {
    pub(crate) identity: Identity,
    pub(crate) size: u64,
    pub(crate) modified: (i64, i64),
    pub(crate) changed: (i64, i64),
    pub(crate) regular: bool,
    pub(crate) links: u64,
    #[cfg(windows)]
    pub(crate) attributes: u32,
}

pub(crate) fn identity(file: &Handle) -> Result<Identity, String> {
    Ok(information(file)?.identity)
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PrivateMetadata {
    information: Information,
    #[cfg(not(windows))]
    mode: u32,
    #[cfg(not(windows))]
    owner: u32,
    #[cfg(windows)]
    pub(crate) descriptor: String,
}

impl PrivateMetadata {
    pub(crate) fn links(&self) -> u64 {
        self.information.links
    }

    pub(crate) fn len(&self) -> u64 {
        self.information.size
    }

    pub(crate) fn dev(&self) -> u64 {
        self.information.identity.0
    }

    pub(crate) fn ino(&self) -> Inode {
        self.information.identity.1
    }

    pub(crate) fn record_mode(&self) -> u32 {
        #[cfg(not(windows))]
        return self.mode & 0o777;
        #[cfg(windows)]
        self.information.attributes
    }
}
