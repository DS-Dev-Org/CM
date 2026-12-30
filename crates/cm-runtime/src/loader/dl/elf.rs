// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use object::elf;
use object::endian::LittleEndian as LE;
use object::read::elf::{Dyn, FileHeader, ProgramHeader};

const MUSL_LIBRARIES: &[&str] = &[
    #[cfg(target_arch = "x86_64")]
    "libc.musl-x86_64.so.1",
    #[cfg(target_arch = "aarch64")]
    "libc.musl-aarch64.so.1",
    "libgcc_s.so.1",
];
#[cfg(target_env = "gnu")]
const GNU_LIBRARIES: &[&str] = &[
    "libc.so.6",
    "libgcc_s.so.1",
    "libm.so.6",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    #[cfg(target_arch = "x86_64")]
    "ld-linux-x86-64.so.2",
    #[cfg(target_arch = "aarch64")]
    "ld-linux-aarch64.so.1",
];
const MACHINE: u64 = if cfg!(target_arch = "aarch64") {
    183
} else {
    62
};

fn bytes(data: &[u8], offset: u64, size: u64) -> Result<&[u8], String> {
    let end = offset.checked_add(size).ok_or("ELF range overflow")?;
    let start = usize::try_from(offset).map_err(|_| "ELF offset overflow")?;
    let end = usize::try_from(end).map_err(|_| "ELF size overflow")?;
    data.get(start..end)
        .ok_or_else(|| "truncated ELF range".into())
}

fn number(data: &[u8], offset: u64, size: u64) -> Result<u64, String> {
    Ok(bytes(data, offset, size)?
        .iter()
        .enumerate()
        .fold(0, |value, (shift, byte)| {
            value | (u64::from(*byte) << (shift * 8))
        }))
}

#[cfg(any(test, feature = "fuzzing"))]
pub(crate) fn check(data: &[u8]) -> Result<Vec<String>, String> {
    inspect(data, None, cfg!(target_env = "musl")).map(|x| x.0)
}

#[cfg(target_env = "gnu")]
pub(super) fn glibc_min(data: &[u8]) -> Result<String, String> {
    let (_, v) = inspect(data, None, false)?;
    // 清单只接受主、次版本。补丁级符号要求向上取整，避免低报。
    let minor = v[1]
        .checked_add(u32::from(v[2] != 0))
        .ok_or("GLIBC minor overflow")?;
    Ok(format!("{}.{minor}", v[0]))
}

pub(crate) fn check_declared(data: &[u8], minimum: &str) -> Result<Vec<String>, String> {
    inspect(data, Some(minimum), cfg!(target_env = "musl")).map(|x| x.0)
}

pub(super) fn check_musl(data: &[u8], minimum: &str) -> Result<Vec<String>, String> {
    inspect(data, Some(minimum), true).map(|x| x.0)
}

fn string(strings: &[u8], position: u64) -> Result<&str, String> {
    let tail = strings
        .get(usize::try_from(position).map_err(|_| "ELF string offset overflow")?..)
        .ok_or("ELF string outside table")?;
    let end = tail
        .iter()
        .position(|b| *b == 0)
        .ok_or("unterminated ELF string")?;
    std::str::from_utf8(&tail[..end]).map_err(|_| "non-UTF8 ELF string".into())
}

#[cfg(any(target_env = "gnu", test))]
fn version(value: &str) -> Result<Vec<u32>, String> {
    let parts: Vec<_> = value.split('.').collect();
    if value.len() > 32 || !(2..=3).contains(&parts.len()) {
        return Err("invalid ELF GLIBC version".into());
    }
    let mut result: Vec<u32> = parts
        .into_iter()
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err("invalid ELF GLIBC version".into());
            }
            part.parse()
                .map_err(|_| "ELF GLIBC version overflow".into())
        })
        .collect::<Result<_, String>>()?;
    result.resize(3, 0);
    Ok(result)
}

fn cpu_notes(data: &[u8]) -> Result<(), String> {
    let mut position = 0_u64;
    while position < data.len() as u64 {
        let names = number(data, position, 4)?;
        let size = number(data, position + 4, 4)?;
        let kind = number(data, position + 8, 4)?;
        if names > 64 * 1024 || size > 64 * 1024 {
            return Err("ELF note exceeds bound".into());
        }
        let name = bytes(data, position + 12, names)?;
        let start = position + 12 + names.next_multiple_of(4);
        let descriptor = bytes(data, start, size)?;
        if name == b"GNU\0" && kind == 5 {
            let mut property = 0_u64;
            while property < size {
                let kind = number(descriptor, property, 4)?;
                let length = number(descriptor, property + 4, 4)?;
                let value = bytes(descriptor, property + 8, length)?;
                if cfg!(target_arch = "aarch64") {
                    if kind == 0xc000_0000 {
                        // AArch64 BTI/PAC/GCS bits declare compatibility, not required ISA.
                        if length != 4 || number(value, 0, 4)? & !7 != 0 {
                            return Err(
                                "invalid or unqualified AArch64 ELF feature declaration".into()
                            );
                        }
                    } else if (0xc000_0000..=0xdfff_ffff).contains(&kind) {
                        return Err("unqualified AArch64 ELF CPU property".into());
                    }
                } else if kind == 0xc000_8002 {
                    if length != 4 || number(value, 0, 4)? & !1 != 0 {
                        return Err("ELF requires an ISA above the declared x86-64 baseline".into());
                    }
                } else if (0xc000_8000..=0xc000_ffff).contains(&kind) {
                    return Err("unsupported mandatory ELF CPU property".into());
                }
                property = property
                    .checked_add(8 + length.next_multiple_of(8))
                    .ok_or("ELF property overflow")?;
                if property > size {
                    return Err("truncated aligned ELF property".into());
                }
            }
        }
        position = start + size.next_multiple_of(4);
        if position > data.len() as u64 {
            return Err("truncated aligned ELF note".into());
        }
    }
    Ok(())
}

fn inspect(
    data: &[u8],
    declared: Option<&str>,
    musl: bool,
) -> Result<(Vec<String>, Vec<u32>), String> {
    if musl && declared.is_some_and(|s| !s.is_empty()) {
        return Err("glibc_min is invalid on musl".into());
    }
    #[cfg(target_env = "gnu")]
    let libraries = if musl { MUSL_LIBRARIES } else { GNU_LIBRARIES };
    #[cfg(target_env = "musl")]
    let libraries = MUSL_LIBRARIES;
    #[cfg(target_env = "musl")]
    let highest = Vec::new();
    #[cfg(target_env = "gnu")]
    let mut highest = vec![2, 0, 0];
    let header = elf::FileHeader64::<LE>::parse(data).map_err(|err| err.to_string())?;
    if !header.is_little_endian()
        || ![elf::ELFOSABI_NONE, elf::ELFOSABI_LINUX].contains(&header.e_ident().os_abi)
        || header.e_type(LE) != elf::ET_DYN
        || u64::from(header.e_machine(LE)) != MACHINE
        || header.e_version(LE) != u32::from(elf::EV_CURRENT)
        || header.e_ehsize(LE) != 64
        || header.e_phentsize(LE) != 56
    {
        return Err(format!(
            "expected an ELF64 little-endian shared object for {}",
            if musl {
                super::MOD_TARGET
            } else {
                super::TARGET
            }
        ));
    }
    if !(1..=256).contains(&header.e_phnum(LE)) {
        return Err("unsupported ELF program-header count".into());
    }
    let segments = header
        .program_headers(LE, data)
        .map_err(|err| err.to_string())?;
    let mut dynamic = None;
    for segment in segments {
        let content = segment
            .data(LE, data)
            .map_err(|_| "truncated ELF segment")?;
        match segment.p_type(LE) {
            elf::PT_DYNAMIC => {
                if dynamic.is_some() {
                    return Err("duplicate ELF dynamic segment".into());
                }
                if !content.len().is_multiple_of(16) || content.len() > 64 * 1024 {
                    return Err("invalid ELF dynamic segment size".into());
                }
                dynamic = segment.dynamic(LE, data).map_err(|err| err.to_string())?;
            }
            elf::PT_INTERP => return Err("ELF executable interpreter is not a Mod library".into()),
            elf::PT_NOTE | elf::PT_GNU_PROPERTY => cpu_notes(content)?,
            _ => {}
        }
    }
    let dynamic = dynamic.ok_or("missing ELF dynamic segment")?;
    let mut needed = Vec::new();
    let mut table = None;
    let mut table_size = None;
    let mut terminated = false;
    let mut version_table = None;
    let mut version_count = None;
    let mut soname = None;
    for entry in dynamic {
        let tag = entry.d_tag(LE);
        let value = entry.d_val(LE);
        match tag {
            0 => {
                terminated = true;
                break;
            }
            1 => needed.push(value),
            5 if table.is_none() => table = Some(value),
            10 if table_size.is_none() => table_size = Some(value),
            14 if soname.is_none() => soname = Some(value),
            0x6fff_fffe if version_table.is_none() => version_table = Some(value),
            0x6fff_ffff if version_count.is_none() => version_count = Some(value),
            14 | 0x6fff_fffe | 0x6fff_ffff => {
                return Err("duplicate ELF version/SONAME declaration".into());
            }
            5 | 10 => return Err("duplicate ELF string-table declaration".into()),
            15 => return Err("ELF RPATH is forbidden".into()),
            29 => return Err("ELF RUNPATH is forbidden".into()),
            0x7fff_fffd | 0x7fff_ffff | 0x6fff_fefb | 0x6fff_fefc => {
                return Err("ELF filters and native audit resolution are unsupported".into());
            }
            _ => {}
        }
    }
    if !terminated || needed.len() > 32 {
        return Err("unterminated or excessive ELF dynamic declarations".into());
    }
    let address = table.ok_or("missing ELF dynamic string table")?;
    let size = table_size.ok_or("missing ELF dynamic string-table size")?;
    if size > 4 * 1024 * 1024 {
        return Err("ELF dynamic string table too large".into());
    }
    let mapped = |address: u64, size: u64| {
        segments
            .iter()
            .filter(|segment| segment.p_type(LE) == elf::PT_LOAD)
            .find_map(|segment| segment.data_range(LE, data, address, size).ok().flatten())
            .ok_or("ELF address is not in a file-backed LOAD segment")
    };
    let strings = mapped(address, size)?;
    if let Some(soname) = soname {
        let name = string(strings, soname)?;
        if name.is_empty() || name.len() > 128 || name.contains(['/', '\\']) {
            return Err("invalid ELF SONAME".into());
        }
    }
    #[cfg(target_arch = "aarch64")]
    let mut frame_version = None;
    match (version_table, version_count) {
        (None, None) => {}
        (Some(mut address), Some(requirement_count)) if (1..=32).contains(&requirement_count) => {
            #[cfg(target_env = "gnu")]
            let actual = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) }
                .to_str()
                .map_err(|_| "glibc identity")?;
            #[cfg(target_env = "gnu")]
            let current = version(actual)?;
            #[cfg(target_env = "gnu")]
            let baseline = declared.unwrap_or("host");
            #[cfg(target_env = "gnu")]
            let declared = declared.filter(|_| !musl).map(version).transpose()?;
            let mut total = 0;
            for index in 0..requirement_count {
                let (entry, _) = object::pod::from_bytes::<elf::Verneed<LE>>(mapped(address, 16)?)
                    .map_err(|_| "ELF Verneed alignment")?;
                if entry.vn_version.get(LE) != elf::VER_NEED_CURRENT {
                    return Err("unsupported ELF Verneed version".into());
                }
                let count = u64::from(entry.vn_cnt.get(LE));
                let dependency = string(strings, entry.vn_file.get(LE).into())?;
                if !libraries.contains(&dependency) || !(1..=256).contains(&count) {
                    return Err(format!(
                        "unsupported ELF version dependency/count: {dependency}"
                    ));
                }
                total += count;
                if total > 1024 {
                    return Err("ELF version requirement budget".into());
                }
                let relative = u64::from(entry.vn_aux.get(LE));
                if relative < 16 {
                    return Err("invalid ELF Vernaux offset".into());
                }
                let mut auxiliary = address
                    .checked_add(relative)
                    .ok_or("ELF version offset overflow")?;
                for number_index in 0..count {
                    let (item, _) =
                        object::pod::from_bytes::<elf::Vernaux<LE>>(mapped(auxiliary, 16)?)
                            .map_err(|_| "ELF Vernaux alignment")?;
                    let name = string(strings, item.vna_name.get(LE).into())?;
                    if musl {
                        match (dependency, name) {
                            ("libgcc_s.so.1", v) if v.starts_with("GCC_") => {}
                            // ARM64 的 libgcc 给帧注册函数使用这个版本名。还要核对实际导入。
                            #[cfg(target_arch = "aarch64")]
                            ("libgcc_s.so.1", "GLIBC_2.0") if frame_version.is_none() => {
                                frame_version = Some(item.vna_other.get(LE));
                            }
                            _ => return Err(format!("unsupported musl symbol version {name}")),
                        }
                    }
                    #[cfg(target_env = "gnu")]
                    if !musl && let Some(requirement) = name.strip_prefix("GLIBC_") {
                        let requirement = version(requirement)?;
                        highest = highest.max(requirement.clone());
                        if requirement > current
                            || declared
                                .as_ref()
                                .is_some_and(|minimum| &requirement > minimum)
                        {
                            return Err(format!(
                                "ELF requires {name}, declared glibc {baseline}, host glibc {actual}"
                            ));
                        }
                    }
                    let next = u64::from(item.vna_next.get(LE));
                    if (number_index + 1 == count && next != 0)
                        || (number_index + 1 < count && next < 16)
                    {
                        return Err("invalid ELF Vernaux chain".into());
                    }
                    auxiliary = auxiliary
                        .checked_add(next)
                        .ok_or("ELF version offset overflow")?;
                }
                let next = u64::from(entry.vn_next.get(LE));
                if (index + 1 == requirement_count && next != 0)
                    || (index + 1 < requirement_count && next < 16)
                {
                    return Err("invalid ELF Verneed chain".into());
                }
                address = address
                    .checked_add(next)
                    .ok_or("ELF version offset overflow")?;
            }
        }
        _ => return Err("invalid ELF version table/count".into()),
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(version) = frame_version {
        let sections = header.sections(LE, data).map_err(|e| e.to_string())?;
        let symbols = sections
            .symbols(LE, data, elf::SHT_DYNSYM)
            .map_err(|e| e.to_string())?;
        let (versions, index) = sections
            .gnu_versym(LE, data)
            .map_err(|e| e.to_string())?
            .ok_or("missing ELF symbol versions")?;
        if version < 2 || index != symbols.section() || versions.len() != symbols.symbols().len() {
            return Err("invalid ELF symbol versions".into());
        }
        // 只接受动态段实际指向的两张表，不能用另一份节表替换版本或符号。
        for (tag, bytes) in [
            (
                elf::DT_SYMTAB,
                object::pod::bytes_of_slice(symbols.symbols()),
            ),
            (elf::DT_VERSYM, object::pod::bytes_of_slice(versions)),
        ] {
            let mut entries = dynamic
                .iter()
                .take_while(|d| d.d_tag(LE) != 0)
                .filter(|d| d.d_tag(LE) == u64::from(tag));
            let addr = entries.next().ok_or("missing ELF table")?.d_val(LE);
            if entries.next().is_some()
                || mapped(addr, bytes.len() as u64)?.as_ptr() != bytes.as_ptr()
            {
                return Err("inconsistent ELF symbol table".into());
            }
        }
        let mut found = false;
        for (sym, ver) in symbols.iter().zip(versions) {
            if ver.0.get(LE) & elf::VERSYM_VERSION != version {
                continue;
            }
            let name = string(strings, sym.st_name.get(LE).into())?;
            if sym.st_shndx.get(LE) != elf::SHN_UNDEF
                || !matches!(name, "__register_frame_info" | "__deregister_frame_info")
            {
                return Err("unexpected libgcc frame import".into());
            }
            found = true;
        }
        if !found {
            return Err("missing libgcc frame imports".into());
        }
    }
    let dependencies: Vec<String> = needed
        .into_iter()
        .map(|position| {
            let position = usize::try_from(position).map_err(|_| "ELF string offset overflow")?;
            let tail = strings
                .get(position..)
                .ok_or("ELF dependency string outside table")?;
            let end = tail
                .iter()
                .position(|byte| *byte == 0)
                .ok_or("unterminated ELF dependency")?;
            let name = std::str::from_utf8(&tail[..end]).map_err(|_| "non-UTF8 ELF dependency")?;
            if !libraries.contains(&name) {
                return Err(format!("unsupported native dependency: {name}"));
            }
            Ok(name.to_string())
        })
        .collect::<Result<_, String>>()?;
    #[cfg(target_arch = "aarch64")]
    if frame_version.is_some() && !dependencies.iter().any(|s| s == "libgcc_s.so.1") {
        return Err("missing libgcc provider".into());
    }
    Ok((dependencies, highest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn incomplete_elf_headers_never_reach_loading(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
            prop_assert!(check(&bytes).is_err());
        }
    }

    #[test]
    fn actual_cpu_requirements_and_glibc_versions_are_bounded() {
        assert!(version("2.2.5").unwrap() > version("2.2").unwrap());
        assert!(version("2.39").unwrap() > version("2.34").unwrap());
        for bad in ["PRIVATE", "2", "2..3", "2.3.bad", "2.3.4.5"] {
            assert!(version(bad).is_err());
        }
        let mut note = Vec::new();
        for value in [4_u32, 16, 5] {
            note.extend_from_slice(&value.to_le_bytes());
        }
        note.extend_from_slice(b"GNU\0");
        let kind: u32 = if MACHINE == 183 {
            0xc000_0000
        } else {
            0xc000_8002
        };
        for value in [kind, 4, 1, 0] {
            note.extend_from_slice(&value.to_le_bytes());
        }
        cpu_notes(&note).unwrap();
        if MACHINE == 183 {
            for features in [0, 1, 2, 4, 7] {
                note[24] = features;
                cpu_notes(&note).unwrap();
            }
            note[16..20].copy_from_slice(&0xc000_8002_u32.to_le_bytes());
            assert!(cpu_notes(&note).is_err());
            note[16..20].copy_from_slice(&kind.to_le_bytes());
        }
        note[24] = if MACHINE == 183 { 8 } else { 2 };
        assert!(cpu_notes(&note).is_err());
        note[24] = 1;
        note[20] = 8;
        assert!(cpu_notes(&note).is_err());
        note[20] = 4;
        for end in 1..note.len() {
            assert!(cpu_notes(&note[..end]).is_err());
        }
    }

    #[cfg(all(target_env = "musl", target_arch = "aarch64"))]
    #[test]
    fn musl_arm64_requires_the_bundled_frame_provider() {
        let path = cm_test_support::build_test_mod("example-tool").unwrap();
        let data = std::fs::read(path).unwrap();
        assert!(check_declared(&data, "").is_ok());
        for original in ["libgcc_s.so.1", "GLIBC_2.0", "__register_frame_info"] {
            let mut other = data.clone();
            let i = other
                .windows(original.len())
                .position(|s| s == original.as_bytes())
                .unwrap();
            other[i] = b'X';
            assert!(check_declared(&other, "").is_err(), "{original}");
        }
    }

    #[test]
    fn truncated_and_wrong_architecture_are_rejected() {
        for data in [&b""[..], &b"not an ELF"[..], &b"\x7fELF\x01\x01\x01"[..]] {
            assert!(check(data).is_err());
        }
        let mut header = vec![0; 64];
        header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        header[16] = 3;
        header[18] = MACHINE as u8;
        header[20] = 1;
        header[52] = 64;
        header[54] = 56;
        assert_eq!(
            check(&header).unwrap_err(),
            "unsupported ELF program-header count"
        );
        header[18] = if MACHINE == 183 { 62 } else { 183 };
        assert!(check(&header).unwrap_err().contains("shared object"));
    }
}
