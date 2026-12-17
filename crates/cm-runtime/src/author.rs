// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 作者工具与安装器共用校验规则。这里只检查字节，不加载动态库。
use crate::{ext, loader, manifest, plan};
use std::collections::BTreeSet;
use std::path::Path;

pub use cm_abi::{ABI_MAJOR, ABI_MINOR, MAX_RESOURCE_BYTES};

pub fn read_payload(path: &Path) -> Result<Vec<u8>, String> {
    // Cargo 可能用硬链接发布编译产物。只从同一个打开的文件读一次，随后验证并打包这份快照。
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("invalid cdylib".into());
    }
    let mut bytes = Vec::new();
    file.take(loader::MAX_PAYLOAD + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > loader::MAX_PAYLOAD {
        return Err("cdylib exceeds limit".into());
    }
    let image = loader::dl::native_image(&bytes)?;
    if image.len() != bytes.len() {
        return Ok(image.to_vec());
    }
    Ok(bytes)
}

pub fn binary(bytes: &[u8]) -> Result<toml::Value, String> {
    toml::Value::try_from(loader::dl::describe_binary(bytes)?).map_err(|e| e.to_string())
}

pub fn resource(root: &Path, path: &str) -> Result<Vec<u8>, String> {
    let resolved = loader::payload_path(root, path)?;
    // 在打开前也检查路径上的父目录，拒绝经符号链接带入项目外的文件。
    for dir in resolved.ancestors().skip(1).take_while(|p| *p != root) {
        if std::fs::symlink_metadata(dir)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err("resource parent is a symbolic link".into());
        }
    }
    loader::read_input(&resolved, MAX_RESOURCE_BYTES).map(|v| v.0)
}

pub fn digest(bytes: &[u8]) -> String {
    loader::hash(bytes)
}

fn validate(m: &manifest::Manifest, baseline: bool) -> Vec<String> {
    let mut errors = Vec::new();
    let version = semver::Version::new(ABI_MAJOR.into(), ABI_MINOR.into(), 0);
    let compat = &m.compat;
    if u32::from(compat.abi_major) != ABI_MAJOR
        || !(u32::from(compat.abi_minor_min)..=u32::from(compat.abi_minor_max)).contains(&ABI_MINOR)
    {
        errors.push(format!("compat.abi: expected ABI {ABI_MAJOR}.{ABI_MINOR}"));
    }
    let range = m.cm_api.as_deref().unwrap_or("");
    if m.format_version != manifest::FORMAT
        || !semver::VersionReq::parse(range).is_ok_and(|req| req.matches(&version))
    {
        errors.push(format!(
            "cm_api: expected format 4 and a range containing {version}"
        ));
    }
    if plan::reserved(&m.id) {
        errors.push("reserved mod id".into());
    }
    let caps = ext::capabilities();
    for cap in &compat.required_capabilities {
        if !caps.contains(cap) {
            errors.push(format!("unsupported capability: {cap}"));
        }
    }
    let mut ids = BTreeSet::new();
    for c in &m.contributions {
        let point = ext::point(&c.kind);
        if !loader::identifier(&c.id) || plan::reserved(&c.id) || !ids.insert(&c.id) {
            errors.push("invalid or duplicate contribution id".into());
        }
        for order in [&c.order_before, &c.order_after] {
            if order.len() > 128 || order.iter().collect::<BTreeSet<_>>().len() != order.len() {
                errors.push(format!("{}: duplicate or excessive order references", c.id));
            }
        }
        if let Err(e) = point
            .validate(&m.id, c)
            .and_then(|_| point.check_since(range))
        {
            errors.push(format!("{}: {e}", c.id));
        }
        if !compat.required_capabilities.contains(&c.capability) {
            errors.push(format!("{}: missing required capability", c.id));
        }
        if c.kind == ext::Kind::Tool
            && (c.description.is_none()
                || c.parameters.as_ref().is_none_or(|p| p["type"] != "object"))
        {
            errors.push(format!(
                "{}: missing tool description or parameter schema",
                c.id
            ));
        }
    }
    if baseline
        && let Some(b) = &m.binary
        && manifest::system_version(&b.glibc_min) > Some((2, 28))
    {
        errors.push(format!(
            "GLIBC_{} exceeds the glibc 2.28 baseline. Build in a manylinux_2_28 container.",
            b.glibc_min
        ));
    }
    errors
}

pub fn check_manifest(bytes: &[u8], baseline: bool) -> Result<(), String> {
    let m = manifest::parse(bytes).map_err(|e| e.message)?;
    let errors = validate(&m, baseline);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

pub fn check_archive(path: &Path) -> Result<(), String> {
    let candidate = loader::candidate(path).map_err(|e| e.message)?;
    let mut errors = validate(&candidate.manifest, true);
    if let Err(e) = candidate.verify() {
        errors.push(e);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}
