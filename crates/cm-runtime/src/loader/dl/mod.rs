// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[cfg(not(windows))]
pub(crate) mod elf;
#[cfg(not(windows))]
mod linux;
#[cfg(windows)]
mod pe;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
pub(crate) use linux::{encode_path, load_entry};
#[cfg(windows)]
pub(crate) use windows::{encode_path, load_entry};

#[cfg(not(windows))]
pub(super) fn native_dependencies(
    binary: &crate::manifest::Binary,
    bytes: &[u8],
) -> Result<Vec<String>, String> {
    elf::check_declared(bytes, &binary.glibc_min)
}

#[cfg(windows)]
pub(super) fn native_dependencies(
    binary: &crate::manifest::Binary,
    bytes: &[u8],
) -> Result<Vec<String>, String> {
    let machine = if cfg!(target_arch = "aarch64") {
        0xaa64
    } else {
        0x8664
    };
    pe::check(bytes, machine, &binary.entry).map(|audit| audit.dependencies)
}

#[cfg(all(not(windows), test))]
pub(crate) use linux::snapshot_path;
#[cfg(not(windows))]
pub(crate) use linux::{Snapshot, sealed_named_snapshot};
#[cfg(windows)]
pub(crate) use windows::Snapshot;

#[cfg(windows)]
pub(crate) fn sealed_named_snapshot(
    bytes: &[u8],
    name: &std::ffi::CStr,
) -> Result<Snapshot, String> {
    Snapshot::create(bytes, name)
}

#[cfg(windows)]
pub(crate) fn snapshot_path(snapshot: &Snapshot) -> std::path::PathBuf {
    snapshot.path().to_path_buf()
}
