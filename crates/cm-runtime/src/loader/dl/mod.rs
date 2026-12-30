// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[cfg(target_os = "linux")]
pub(crate) mod elf;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(test, target_os = "macos"))]
mod macho;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::{Snapshot, encode_path, load_entry, sealed_named_snapshot, snapshot_path};
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
pub const TARGET: &str = "x86_64-apple-darwin";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const TARGET: &str = "aarch64-apple-darwin";
#[cfg(windows)]
mod pe;
#[cfg(windows)]
mod windows;

// 作者工具可以运行在 GNU 系统上。打包的目标由架构决定。
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const MOD_TARGET: &str = "x86_64-unknown-linux-musl";
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub const MOD_TARGET: &str = "aarch64-unknown-linux-musl";
#[cfg(not(target_os = "linux"))]
pub const MOD_TARGET: &str = TARGET;
#[cfg(all(target_os = "linux", target_env = "musl"))]
pub const TARGET: &str = MOD_TARGET;
#[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64"))]
pub const TARGET: &str = "x86_64-unknown-linux-gnu";
#[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "aarch64"))]
pub const TARGET: &str = "aarch64-unknown-linux-gnu";
#[cfg(all(windows, target_arch = "x86_64"))]
pub const TARGET: &str = "x86_64-pc-windows-msvc";
#[cfg(all(windows, target_arch = "aarch64"))]
pub const TARGET: &str = "aarch64-pc-windows-msvc";
#[cfg(target_arch = "x86_64")]
pub(crate) const CPU: &str = "x86-64";
#[cfg(target_arch = "aarch64")]
pub(crate) const CPU: &str = "armv8-a";

#[cfg(windows)]
pub(crate) fn windows_system_version() -> Result<String, String> {
    #[repr(C)]
    struct Version {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        _service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        #[link_name = "RtlGetVersion"]
        fn native_version(version: *mut Version) -> i32;
    }
    let mut version = Version {
        size: std::mem::size_of::<Version>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        _service_pack: [0; 128],
    };
    if unsafe { native_version(&mut version) } != 0
        || version.platform != 2
        || version.major == 0
        || version.build == 0
    {
        return Err("cannot identify native Windows version".into());
    }
    Ok(format!(
        "{}.{}.{}",
        version.major, version.minor, version.build
    ))
}

pub(crate) fn check_minimum(binary: &crate::manifest::Binary) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if !binary.valid_platform() {
        return Err("invalid macOS binary declaration".into());
    }
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    if binary.target != TARGET || !binary.valid_platform() {
        return Err("expected a native musl library without glibc_min".into());
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    use crate::manifest::system_version;
    #[cfg(windows)]
    use crate::manifest::windows_version;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let actual = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) }
            .to_str()
            .map_err(|_| "glibc identity")?;
        if system_version(actual) < system_version(&binary.glibc_min) {
            return Err(format!(
                "binary.glibc_min: mod requires {}, host provides {actual}",
                binary.glibc_min
            ));
        }
    }
    #[cfg(windows)]
    {
        let actual = windows_system_version()?;
        let actual = windows_version(&actual).ok_or("native Windows identity")?;
        let minimum = binary
            .windows_min
            .as_deref()
            .and_then(windows_version)
            .ok_or("binary.windows_min: invalid system declaration")?;
        if actual < minimum {
            return Err(format!(
                "binary.windows_min: mod requires {}, host provides {}.{}.{}",
                binary.windows_min.as_deref().unwrap_or(""),
                actual.0,
                actual.1,
                actual.2
            ));
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{encode_path, load_entry};
#[cfg(windows)]
pub(crate) use windows::{encode_path, load_entry, prepare_snapshots};

#[cfg(target_os = "linux")]
pub(super) fn native_dependencies(
    binary: &crate::manifest::Binary,
    bytes: &[u8],
) -> Result<Vec<String>, String> {
    if binary.target == MOD_TARGET {
        return elf::check_musl(bytes, &binary.glibc_min)
            .map_err(|e| format!("{e}. Rebuild for {MOD_TARGET}."));
    }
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

#[cfg(target_os = "macos")]
pub(super) fn native_dependencies(
    binary: &crate::manifest::Binary,
    bytes: &[u8],
) -> Result<Vec<String>, String> {
    macho::check(bytes, &binary.entry)
}

pub(crate) fn native_image(bytes: &[u8]) -> Result<&[u8], String> {
    #[cfg(target_os = "macos")]
    return macho::native(bytes);
    #[cfg(not(target_os = "macos"))]
    Ok(bytes)
}

pub(crate) fn describe_binary(
    bytes: &[u8],
    target: &str,
) -> Result<crate::manifest::Binary, String> {
    let binary = crate::manifest::Binary {
        path: format!("payload.{}", std::env::consts::DLL_EXTENSION),
        target: target.into(),
        cpu: CPU.into(),
        entry: "cm_mod_entry".into(),
        size: bytes.len() as u64,
        sha256: crate::loader::hash(bytes),
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        glibc_min: if target == TARGET {
            elf::glibc_min(bytes)?
        } else {
            String::new()
        },
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        glibc_min: String::new(),
        windows_min: cfg!(windows).then(|| "10.0.19041".into()),
    };
    if target == MOD_TARGET {
        native_dependencies(&binary, bytes).map_err(|e| format!("{}: {e}", binary.path))?;
    }
    Ok(binary)
}

#[cfg(all(target_os = "linux", test))]
pub(crate) use linux::snapshot_path;
#[cfg(target_os = "linux")]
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
