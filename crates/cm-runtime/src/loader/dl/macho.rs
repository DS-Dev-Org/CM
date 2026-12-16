// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 校验与加载使用同一份本机切片。通用文件的其他架构不参与动态加载。
use object::read::macho::{FatArch, MachHeader, MachOFatFile32, MachOFatFile64, MachOFile64};
use object::{FileKind, LittleEndian as LE, Object, macho as m};

const CPU: u32 = if cfg!(target_arch = "aarch64") {
    m::CPU_TYPE_ARM64
} else {
    m::CPU_TYPE_X86_64
};

fn select<'a>(bytes: &'a [u8], arches: &[impl FatArch]) -> Result<&'a [u8], String> {
    let mut matching = arches.iter().filter(|a| a.cputype() == CPU);
    let arch = matching.next().ok_or_else(wrong_arch)?;
    if matching.next().is_some() {
        return Err("ambiguous native Mach-O slices".into());
    }
    arch.data(bytes).map_err(|e| e.to_string())
}

fn wrong_arch() -> String {
    format!(
        "wrong Mach-O architecture, expected {}",
        std::env::consts::ARCH
    )
}

pub(super) fn native(bytes: &[u8]) -> Result<&[u8], String> {
    let image = match FileKind::parse(bytes).map_err(|e| e.to_string())? {
        FileKind::MachO64 => bytes,
        FileKind::MachOFat32 => {
            let fat = MachOFatFile32::parse(bytes).map_err(|e| e.to_string())?;
            select(bytes, fat.arches())?
        }
        FileKind::MachOFat64 => {
            let fat = MachOFatFile64::parse(bytes).map_err(|e| e.to_string())?;
            select(bytes, fat.arches())?
        }
        _ => return Err(wrong_arch()),
    };
    let header = m::MachHeader64::<LE>::parse(image, 0).map_err(|e| e.to_string())?;
    if header.cputype(LE) != CPU {
        return Err(wrong_arch());
    }
    if header.filetype(LE) != m::MH_DYLIB {
        return Err("expected a Mach-O dynamic library".into());
    }
    Ok(image)
}

fn system_library(name: &str) -> bool {
    (name.starts_with("/usr/lib/") || name.starts_with("/System/Library/"))
        && !name.contains('\\')
        && name[1..]
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

pub(super) fn check(bytes: &[u8], entry: &str) -> Result<Vec<String>, String> {
    let image = native(bytes)?;
    let file = MachOFile64::<LE>::parse(image).map_err(|e| e.to_string())?;
    let mut commands = file.macho_load_commands().map_err(|e| e.to_string())?;
    let mut remaining = file.macho_header().sizeofcmds(LE);
    let mut needed = Vec::new();
    while let Some(cmd) = commands.next().map_err(|e| e.to_string())? {
        remaining = remaining
            .checked_sub(cmd.cmdsize())
            .ok_or("invalid load command size")?;
        match cmd.cmd() {
            m::LC_RPATH => return Err("Mach-O LC_RPATH is forbidden".into()),
            m::LC_LOADFVMLIB
            | m::LC_PREBOUND_DYLIB
            | m::LC_DYLD_ENVIRONMENT
            | m::LC_LOAD_DYLINKER => {
                return Err("unexpected Mach-O loader command".into());
            }
            _ => {}
        }
        if let Some(dylib) = cmd.dylib().map_err(|e| e.to_string())? {
            let name = cmd
                .string(LE, dylib.dylib.name)
                .map_err(|e| e.to_string())?;
            let name = std::str::from_utf8(name).map_err(|_| "invalid Mach-O library name")?;
            if !system_library(name) {
                return Err(format!(
                    "Mach-O dependency outside the system allowlist: {name}"
                ));
            }
            needed.push(name.to_owned());
        }
    }
    if remaining != 0 {
        return Err("inconsistent Mach-O load command table".into());
    }
    let symbol = format!("_{entry}");
    if !file
        .exports()
        .map_err(|e| e.to_string())?
        .iter()
        .any(|e| e.name() == symbol.as_bytes())
    {
        return Err(format!("missing Mach-O export {entry}"));
    }
    Ok(needed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thin(cpu: u32, command: u32, name: &str) -> Vec<u8> {
        let len = (24 + name.len() + 1).next_multiple_of(8);
        let mut data: Vec<_> = [
            m::MH_MAGIC_64,
            cpu,
            0,
            m::MH_DYLIB,
            1,
            len as u32,
            0,
            0,
            command,
            len as u32,
            24,
            0,
            0,
            0,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
        data.extend_from_slice(name.as_bytes());
        data.resize(32 + len, 0);
        data
    }

    #[test]
    fn linkedit_segment_without_sections_is_valid() {
        // 链接器会生成没有 section 的 __LINKEDIT 段。空表也必须可读。
        let mut image: Vec<_> = [
            m::MH_MAGIC_64,
            CPU,
            0,
            m::MH_DYLIB,
            1,
            72,
            0,
            0,
            m::LC_SEGMENT_64,
            72,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
        image.extend_from_slice(b"__LINKEDIT");
        image.resize(32 + 72, 0);
        MachOFile64::<LE>::parse(native(&image).unwrap()).unwrap();
        image[32 + 64] = 1; // nsects 超过命令中实际的 section 数量。
        assert!(MachOFile64::<LE>::parse(image.as_slice()).is_err());
    }

    #[test]
    fn only_system_libraries_without_rpath() {
        for good in [
            "/usr/lib/libSystem.B.dylib",
            "/System/Library/Frameworks/Security.framework/Versions/A/Security",
        ] {
            assert!(system_library(good));
        }
        for bad in [
            "@rpath/libx.dylib",
            "/usr/lib/../local/libx.dylib",
            "/usr/libfoo/a",
            "/tmp/a",
            "@loader_path/a",
        ] {
            let err = check(&thin(CPU, m::LC_LOAD_WEAK_DYLIB, bad), "cm_mod_entry").unwrap_err();
            assert!(err.contains("allowlist"), "{err}");
        }
        assert!(
            check(&thin(CPU, m::LC_RPATH, "/usr/lib"), "cm_mod_entry")
                .unwrap_err()
                .contains("LC_RPATH")
        );
    }

    #[test]
    fn fat_headers_must_match_the_actual_native_slice() {
        let other = if CPU == m::CPU_TYPE_ARM64 {
            m::CPU_TYPE_X86_64
        } else {
            m::CPU_TYPE_ARM64
        };
        let good = thin(CPU, m::LC_LOAD_DYLIB, "/usr/lib/libSystem.B.dylib");
        let bad = thin(other, m::LC_LOAD_DYLIB, "/usr/lib/libSystem.B.dylib");
        assert!(native(&bad).unwrap_err().contains(std::env::consts::ARCH));
        let mut fat: Vec<_> = [
            m::FAT_MAGIC,
            2,
            other,
            0,
            48,
            bad.len() as u32,
            0,
            CPU,
            0,
            48 + bad.len() as u32,
            good.len() as u32,
            0,
        ]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect();
        fat.extend(&bad);
        fat.extend(&good);
        assert_eq!(native(&fat).unwrap(), good);
        fat.truncate(48 + bad.len());
        assert!(native(&fat).is_err());
        fat.extend(&bad);
        assert!(native(&fat).is_err());
        fat[28..32].copy_from_slice(&other.to_be_bytes());
        assert!(native(&fat).is_err());
    }
}
