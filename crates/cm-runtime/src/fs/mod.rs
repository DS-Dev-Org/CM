// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod directory;
pub(crate) mod fault;
mod input;
mod sys;

pub(crate) use directory::{Directory, discard};
pub(crate) use input::{Pin, hash, read_input};
pub(crate) use sys::{
    Handle, Identity, entries, entry_is_dir, identity, information, open_at, open_directory,
    try_lock,
};
#[cfg(windows)]
pub(crate) use sys::{Information, open_lock};
