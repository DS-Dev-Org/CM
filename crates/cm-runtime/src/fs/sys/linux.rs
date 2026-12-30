// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::Handle;
use std::ffi::CStr;
use std::os::fd::{AsRawFd, RawFd};

pub(super) fn rename_at(fd: RawFd, from: &CStr, to: &CStr, exclusive: bool) -> libc::c_int {
    let flags = if exclusive { libc::RENAME_NOREPLACE } else { 0 };
    #[cfg(target_env = "gnu")]
    let result = unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), flags) };
    // musl 的 libc 绑定没有 renameat2。保留内核的禁止覆盖语义和 errno。
    #[cfg(target_env = "musl")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            fd,
            from.as_ptr(),
            fd,
            to.as_ptr(),
            flags,
        ) as libc::c_int
    };
    result
}

pub(crate) fn reflink(src: &Handle, dst: &Handle, _size: u64) -> bool {
    // Linux UAPI _IOW(0x94, 9, int). musl 使用 int，glibc 使用 unsigned long。
    let ficlone = 0x4004_9409;
    unsafe { libc::ioctl(dst.as_raw_fd(), ficlone, src.as_raw_fd()) == 0 }
}

#[cfg(all(test, target_env = "musl"))]
#[test]
fn musl_rename_preserves_exclusive_publication() {
    use std::fs;
    use std::io::{Error, ErrorKind};

    let home = cm_test_support::TempHome::new().unwrap();
    let dir = fs::File::open(home.path()).unwrap();
    let src = home.path().join("src");
    let dst = home.path().join("dst");
    fs::write(&src, b"new").unwrap();
    fs::write(&dst, b"old").unwrap();
    assert_eq!(rename_at(dir.as_raw_fd(), c"src", c"dst", true), -1);
    assert_eq!(Error::last_os_error().kind(), ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&dst).unwrap(), b"old");
    assert_eq!(rename_at(dir.as_raw_fd(), c"src", c"dst", false), 0);
    assert_eq!(fs::read(&dst).unwrap(), b"new");
    assert!(!src.exists());
}
