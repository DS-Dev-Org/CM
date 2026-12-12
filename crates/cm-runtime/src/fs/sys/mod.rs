// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[cfg(not(windows))]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
pub(crate) use linux::{
    Handle, entries, entry_is_dir, information, open_at, open_directory, try_lock,
};
#[cfg(not(windows))]
pub(super) use linux::{discard_file, rename, write_file};
#[cfg(windows)]
pub(crate) use windows::{
    Handle, entries, entry_is_dir, information, open_at, open_directory, open_lock, try_lock,
};

#[cfg(not(windows))]
pub(crate) type Identity = (u64, u64);
#[cfg(windows)]
pub(crate) type Identity = (u64, [u8; 16]);

#[derive(Clone, PartialEq, Eq)]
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
