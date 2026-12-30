// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[cfg(windows)]
use super::{Information, information, open_at, open_directory};
use sha2::{Digest, Sha256};
#[cfg(not(windows))]
use std::fs::{self, File};
use std::io::Read;
#[cfg(not(windows))]
use std::io::{Seek, SeekFrom};
#[cfg(not(windows))]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::path::Component;
use std::path::{Path, PathBuf};

#[cfg(feature = "shared-host")]
pub(crate) fn worker_command(worker: &Path) -> std::io::Result<std::process::Command> {
    use std::process::{Command, Stdio};
    let bin = worker.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    if cfg!(all(target_os = "linux", not(target_env = "musl"))) {
        return Err(std::io::ErrorKind::Unsupported.into());
    }
    #[cfg(target_env = "musl")]
    let mut command = {
        let mut command = Command::new(bin.join(super::MUSL_LOADER));
        command.arg("--library-path").arg(bin).arg(worker);
        command
    };
    #[cfg(not(target_env = "musl"))]
    let mut command = Command::new(worker);
    command
        .current_dir(bin)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(command)
}

pub(crate) fn random_bytes(bytes: &mut [u8]) -> std::io::Result<()> {
    #[cfg(not(windows))]
    {
        File::open("/dev/urandom")?.read_exact(bytes)
    }
    #[cfg(windows)]
    {
        unsafe extern "system" {
            #[link_name = "BCryptGenRandom"]
            fn random(
                algorithm: *mut std::ffi::c_void,
                bytes: *mut u8,
                length: u32,
                flags: u32,
            ) -> i32;
        }
        let length = u32::try_from(bytes.len()).map_err(std::io::Error::other)?;
        if unsafe { random(std::ptr::null_mut(), bytes.as_mut_ptr(), length, 2) } < 0 {
            return Err(std::io::Error::other("system random generator failed"));
        }
        Ok(())
    }
}

pub(crate) fn current_executable() -> std::io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let executable = fs::canonicalize("/proc/self/exe")?;
        #[cfg(all(target_env = "musl", not(target_feature = "crt-static")))]
        if executable
            .file_name()
            .is_some_and(|s| s == super::MUSL_LOADER)
        {
            // 直接运行随包加载器时 /proc/self/exe 指向加载器。以映射和文件身份核实同目录的工作程序。
            let worker = executable.with_file_name("cm-mod-host");
            let meta = fs::symlink_metadata(&worker)?;
            let expected = worker.to_str().ok_or(std::io::ErrorKind::InvalidData)?;
            let maps = fs::read_to_string("/proc/self/maps")?;
            let mapped = maps.lines().any(|line| {
                let mut fields = line.split_whitespace();
                let Some(rights) = fields.nth(1) else {
                    return false;
                };
                let Some(dev) = fields.nth(1).and_then(|value| value.split_once(':')) else {
                    return false;
                };
                rights.contains('x')
                    && u32::from_str_radix(dev.0, 16).ok() == Some(libc::major(meta.dev()))
                    && u32::from_str_radix(dev.1, 16).ok() == Some(libc::minor(meta.dev()))
                    && fields.next().and_then(|value| value.parse::<u64>().ok()) == Some(meta.ino())
                    && line.ends_with(expected)
            });
            if !meta.is_file() || !mapped {
                return Err(std::io::Error::other("unverified musl worker mapping"));
            }
            return Ok(worker);
        }
        Ok(executable)
    }
    #[cfg(target_os = "macos")]
    {
        fs::canonicalize(std::env::current_exe()?)
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let path = std::env::current_exe()?;
        match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(_) => Ok(path),
                Prefix::VerbatimDisk(drive) => {
                    let mut normal = PathBuf::from(format!("{}:\\", char::from(drive)));
                    for component in path.components().skip(2) {
                        normal.push(component.as_os_str());
                    }
                    Ok(normal)
                }
                _ => Err(std::io::Error::other(
                    "Host executable must be on a local drive",
                )),
            },
            _ => Err(std::io::Error::other(
                "Host executable path is not absolute",
            )),
        }
    }
}

#[cfg(windows)]
pub(crate) fn executable_hash(path: &Path) -> Result<String, String> {
    #[cfg(feature = "fault-injection")]
    crate::fs::fault::hashed(path);
    let parent = open_directory(path.parent().ok_or("missing executable parent")?)?;
    let mut file = open_at(
        &parent,
        path.file_name().ok_or("missing executable name")?,
        false,
    )?;
    let before: Information = information(&file)?;
    if !before.regular {
        return Err("Host executable must be a regular file".into());
    }
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let length = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if length == 0 {
            break;
        }
        digest.update(&buffer[..length]);
    }
    if before != information(&file)? {
        return Err("Host executable changed while hashing".into());
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(not(windows))]
pub(crate) fn executable_hash(path: &Path) -> Result<String, String> {
    #[cfg(feature = "fault-injection")]
    crate::fs::fault::hashed(path);
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Host executable must be a regular file".into());
    }
    let mut buffer = [0_u8; 64 * 1024];
    let mut previous = None;
    for _ in 0..2 {
        let mut digest = Sha256::new();
        loop {
            let length = file.read(&mut buffer).map_err(|e| e.to_string())?;
            if length == 0 {
                break;
            }
            digest.update(&buffer[..length]);
        }
        let current = file.metadata().map_err(|e| e.to_string())?;
        if metadata.dev() != current.dev()
            || metadata.ino() != current.ino()
            || metadata.len() != current.len()
            || metadata.mtime() != current.mtime()
            || metadata.mtime_nsec() != current.mtime_nsec()
        {
            return Err("Host executable changed while hashing".into());
        }
        let digest = format!("{:x}", digest.finalize());
        if file_stamp(&metadata) == file_stamp(&current) || previous.as_ref() == Some(&digest) {
            return Ok(digest);
        }
        // Linking a shared executable changes ctime; confirm its bytes with a second full read.
        previous = Some(digest);
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    }
    Err("Host executable changed while hashing".into())
}

#[cfg(not(windows))]
fn file_stamp(metadata: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}
