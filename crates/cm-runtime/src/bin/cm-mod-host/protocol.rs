// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 隔离原型仅支持握手和会话探测。没有动态库、服务或工具执行入口。
use cm_runtime::{host::HostIdentity, index::read_transport_file};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::env;
use std::io::{Read, Write};
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug)]
pub struct Package {
    pub worker: PathBuf,
    pub target: String,
    pub inventory: [u8; 32],
}

impl Package {
    pub fn read() -> Result<Self> {
        let exe = env::current_exe()?;
        let bin = exe.parent().filter(|p| p.ends_with("bin")).ok_or("bin")?;
        let root = bin.parent().ok_or("package")?;
        let name = format!("bin/cm-mod-host{}", env::consts::EXE_SUFFIX);
        let worker = root.join(&name);
        let limit = 4 * 1024 * 1024;
        let inventory = root.join("cm-runtime-files.json");
        let bytes = read_transport_file(&inventory, limit)?;
        let files: Value = serde_json::from_slice(&bytes)?;
        // 现役清单只要求 cm 等已有成员。另核实新目标没有被遗漏或改作链接。
        let entry = files["files"]
            .as_array()
            .ok_or("package files")?
            .iter()
            .find(|item| item["path"] == name && item["mode"] == "100755")
            .ok_or("missing worker")?;
        cm_runtime::package::preflight()?;
        let record = read_transport_file(&root.join("cm-host.json"), limit)?;
        let record: Value = serde_json::from_slice(&record)?;
        let identity = HostIdentity::for_executable(&record, &worker)?;
        if entry["sha256"] != identity.executable_sha256
            || read_transport_file(&inventory, limit)? != bytes
        {
            return Err("unverified worker".into());
        }
        Ok(Self {
            worker,
            target: identity.target,
            inventory: Sha256::digest(bytes).into(),
        })
    }

    pub fn greeting(&self) -> Vec<u8> {
        let mut header = b"CMH\x01".to_vec();
        header.extend(self.inventory);
        header.extend(self.target.as_bytes());
        header
    }
}

pub fn serve(mut input: impl Read, mut output: impl Write) -> Result<()> {
    let package = Package::read()?;
    if env::current_exe()? != package.worker {
        return Err("unexpected worker path".into());
    }
    let expected = package.greeting();
    let mut header = vec![0; expected.len()];
    input.read_exact(&mut header)?;
    if header != expected {
        return Err("worker handshake mismatch".into());
    }
    let mut id = [0; 16];
    input.read_exact(&mut id)?;
    if id == [0; 16] {
        return Err("empty session".into());
    }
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
