// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::Handle;
use std::ffi::CStr;
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};

// macOS 的系统临时目录可能以 /var 或 /tmp 开头。只展开这两个固定系统别名，
// 其余每一层仍用 O_NOFOLLOW 打开，不能对用户控制的完整路径做 canonicalize。
pub(super) fn system_path(path: &Path) -> PathBuf {
    for (alias, real) in [("/var", "/private/var"), ("/tmp", "/private/tmp")] {
        if let Ok(rest) = path.strip_prefix(alias)
            && std::fs::read_link(alias)
                .is_ok_and(|link| link == Path::new(real) || link == Path::new(&real[1..]))
        {
            return Path::new(real).join(rest);
        }
    }
    path.to_owned()
}

pub(super) fn rename_at(fd: RawFd, from: &CStr, to: &CStr, exclusive: bool) -> libc::c_int {
    let flags = if exclusive { libc::RENAME_EXCL } else { 0 };
    unsafe { libc::renameatx_np(fd, from.as_ptr(), fd, to.as_ptr(), flags) }
}

// fclonefileat 需要尚不存在的路径，不能克隆到已独占打开的目标。使用状态层的逐字节复制。
pub(crate) fn reflink(_src: &Handle, _dst: &Handle, _size: u64) -> bool {
    false
}
