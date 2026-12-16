// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::Handle;
use std::ffi::CStr;
use std::os::fd::{AsRawFd, RawFd};

pub(super) fn rename_at(fd: RawFd, from: &CStr, to: &CStr, exclusive: bool) -> libc::c_int {
    let flags = if exclusive { libc::RENAME_NOREPLACE } else { 0 };
    unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), flags) }
}

pub(crate) fn reflink(src: &Handle, dst: &Handle, _size: u64) -> bool {
    // Linux UAPI _IOW(0x94, 9, int), identical on the two supported GNU targets.
    const FICLONE: libc::c_ulong = 0x4004_9409;
    unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE, src.as_raw_fd()) == 0 }
}
