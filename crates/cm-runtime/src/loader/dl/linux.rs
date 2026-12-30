// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::FromRawFd;

use crate::fs::hash;

pub(crate) type Snapshot = File;

pub(crate) fn sealed_named_snapshot(
    bytes: &[u8],
    name: &std::ffi::CStr,
) -> Result<Snapshot, String> {
    // Seal the verified buffer, never reopen the package path for dlopen.
    let fd =
        unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(format!("memfd_create: {}", std::io::Error::last_os_error()));
    }
    let mut writer = unsafe { File::from_raw_fd(fd) };
    writer.write_all(bytes).map_err(|e| e.to_string())?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0
        || unsafe { libc::fcntl(fd, libc::F_GET_SEALS) } & seals != seals
    {
        return Err(format!(
            "required memfd seals unavailable: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut snapshot = File::open(format!("/proc/self/fd/{fd}")).map_err(|e| e.to_string())?;
    let mut sealed = Vec::new();
    snapshot
        .read_to_end(&mut sealed)
        .map_err(|e| e.to_string())?;
    if hash(&sealed) != hash(bytes) {
        return Err("sealed payload identity drift".into());
    }
    snapshot
        .seek(SeekFrom::Start(0))
        .map_err(|e| e.to_string())?;
    drop(writer);
    Ok(snapshot)
}

#[cfg(any(test, not(all(target_env = "musl", target_feature = "crt-static"))))]
pub(crate) fn snapshot_path(snapshot: &File) -> std::path::PathBuf {
    use std::os::fd::AsRawFd;
    format!("/proc/self/fd/{}", snapshot.as_raw_fd()).into()
}

// 静态主程序只做校验，不能通过进程内加载回退到 GNU 包。
#[cfg(all(target_env = "musl", target_feature = "crt-static"))]
pub(crate) fn load_entry(
    _: &std::path::Path,
    _: &[u8],
    _: &[String],
) -> Result<cm_abi::ModEntry, String> {
    Err("native mods require the matching cm-mod-host process".into())
}

#[cfg(not(all(target_env = "musl", target_feature = "crt-static")))]
pub(crate) fn load_entry(
    _home: &std::path::Path,
    bytes: &[u8],
    _dependencies: &[String],
) -> Result<cm_abi::ModEntry, String> {
    use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
    let snapshot = sealed_named_snapshot(bytes, c"cm-mod-payload")?;
    let library = unsafe { Library::open(Some(snapshot_path(&snapshot)), RTLD_LOCAL | RTLD_NOW) }
        .map_err(|err| err.to_string())?;
    // 加载器可能缓存 dlopen 的路径，实例退役后也必须保留 fd 与映射。
    let (library, _) = Box::leak(Box::new((library, snapshot)));
    unsafe { library.get::<cm_abi::ModEntry>(b"cm_mod_entry\0") }
        .map(|entry| *entry)
        .map_err(|err| err.to_string())
}

pub(crate) fn encode_path(path: &std::path::Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(all(test, target_env = "musl", target_feature = "crt-static"))]
#[test]
fn musl_static_host_refuses_direct_load_and_glibc() {
    let result = load_entry(std::path::Path::new("."), &[], &[]);
    assert!(matches!(result, Err(msg) if msg.contains("cm-mod-host")));
    let error = super::elf::check_declared(&[], "2.17").unwrap_err();
    assert!(error.contains("glibc_min"));
}
