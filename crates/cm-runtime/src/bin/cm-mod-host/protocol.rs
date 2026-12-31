// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 包身份、握手和会话探测。第二版握手只在独立工作进程中开放原生请求。
use cm_runtime::{host::HostIdentity, index::read_transport_file};
use object::{Architecture, BinaryFormat, Object, ObjectKind};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::env;
use std::io::{Read, Write};
use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[cfg(feature = "mod-host-prototype")]
use cm_runtime::package::worker_process_image as program;
#[cfg(not(feature = "mod-host-prototype"))]
use std::env::current_exe as program;

// 原型只接受当前系统的单架构程序。HostIdentity 的 target 来自编译配置，
// 不能代替对工作程序本身的检查。Linux PIE 和共享库使用相同的 ELF 类型。
pub fn check_image(bytes: &[u8], target: &str) -> Result<()> {
    let image = object::File::parse(bytes).map_err(|_| "invalid worker image")?;
    let format = if cfg!(windows) {
        BinaryFormat::Pe
    } else {
        BinaryFormat::native_object()
    };
    let executable = match (format, image.kind()) {
        (_, ObjectKind::Executable) => true,
        (BinaryFormat::Elf, ObjectKind::Dynamic) => image.entry() != 0,
        _ => false,
    };
    if image.format() != format || !executable || !image.is_64() || !image.is_little_endian() {
        return Err("invalid worker image".into());
    }
    let arch = match image.architecture() {
        Architecture::X86_64 => "x86_64",
        Architecture::Aarch64 => "aarch64",
        _ => return Err("unsupported worker architecture".into()),
    };
    if image.sub_architecture().is_some() || target.split('-').next() != Some(arch) {
        return Err("worker architecture mismatch".into());
    }
    Ok(())
}

#[derive(Debug)]
pub struct Package {
    pub worker: PathBuf,
    pub target: String,
    pub inventory: [u8; 32],
}

impl Package {
    pub fn read(expected: Option<(&HostIdentity, &str)>) -> Result<Self> {
        let exe = program()?;
        let bin = exe.parent().filter(|p| p.ends_with("bin")).ok_or("bin")?;
        let root = bin.parent().ok_or("package")?;
        let name = format!("bin/cm-mod-host{}", env::consts::EXE_SUFFIX);
        let worker = root.join(&name);
        let limit = 4 * 1024 * 1024;
        let inventory = root.join("cm-runtime-files.json");
        let bytes = read_transport_file(&inventory, limit)?;
        let digest = Sha256::digest(&bytes);
        let files: Value = serde_json::from_slice(&bytes)?;
        // 现役清单只要求 cm 等已有成员。另核实新目标没有被遗漏或改作链接。
        let members = files["files"].as_array().ok_or("package files")?;
        let entry = members
            .iter()
            .find(|item| item["path"] == name && item["mode"] == "100755")
            .ok_or("missing worker")?;
        #[cfg(target_env = "musl")]
        for member in [cm_runtime::package::MUSL_LOADER, "libgcc_s.so.1"] {
            let path = format!("bin/{member}");
            if !members
                .iter()
                .any(|item| item["path"] == path && item["mode"] == "100755")
            {
                return Err("missing musl runtime member".into());
            }
        }
        #[cfg(feature = "mod-host-prototype")]
        cm_runtime::package::worker_preflight()?;
        #[cfg(not(feature = "mod-host-prototype"))]
        cm_runtime::package::preflight()?;
        let record = read_transport_file(&root.join("cm-host.json"), limit)?;
        let record: Value = serde_json::from_slice(&record)?;
        let host = bin.join(format!("cm{}", env::consts::EXE_SUFFIX));
        let identity = HostIdentity::for_executable(&record, &host)?;
        if let Some((planned, pinned)) = expected {
            if exe != host || planned != &identity {
                return Err("unexpected host".into());
            }
            if pinned != format!("{digest:x}") {
                return Err("unexpected package".into());
            }
        }
        let image = read_transport_file(&worker, 256 * 1024 * 1024)?;
        if entry["sha256"] != format!("{:x}", Sha256::digest(&image))
            || read_transport_file(&inventory, limit)? != bytes
        {
            return Err("unverified worker".into());
        }
        check_image(&image, &identity.target)?;
        Ok(Self {
            worker,
            target: identity.target,
            inventory: digest.into(),
        })
    }

    pub fn greeting(&self) -> Vec<u8> {
        let mut header = b"CMH\x01".to_vec();
        header.extend(self.inventory);
        header.extend(self.target.as_bytes());
        header
    }
}

pub fn handshake(mut input: impl Read) -> Result<(Package, [u8; 16], u8)> {
    let package = Package::read(None)?;
    if program()? != package.worker {
        return Err("unexpected worker path".into());
    }
    let expected = package.greeting();
    let mut header = vec![0; expected.len()];
    input.read_exact(&mut header)?;
    let version = header[3];
    #[cfg(feature = "shared-host")]
    let shared = version == cm_runtime::runtime::SHARED_VERSION;
    #[cfg(not(feature = "shared-host"))]
    let shared = false;
    if !cfg!(test) && (version == 2 || shared) {
        header[3] = 1;
    }
    if header != expected {
        return Err("worker handshake mismatch".into());
    }
    let mut id = [0; 16];
    input.read_exact(&mut id)?;
    if id == [0; 16] {
        return Err("empty session".into());
    }
    Ok((package, id, version))
}

#[cfg(test)]
pub fn serve(mut input: impl Read, output: impl Write) -> Result<()> {
    let (_, id, version) = handshake(&mut input)?;
    if version != 1 {
        return Err("native worker required".into());
    }
    probe(input, output, id)
}

pub fn probe(mut input: impl Read, mut output: impl Write, id: [u8; 16]) -> Result<()> {
    loop {
        output.write_all(&id)?;
        output.flush()?;
        let mut probe = [0; 16];
        if input.read(&mut probe[..1])? == 0 {
            return Ok(());
        }
        input.read_exact(&mut probe[1..])?;
        if probe != id {
            return Err("foreign session".into());
        }
    }
}
