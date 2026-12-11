// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use codex_modloader_abi::{ABI_MAJOR, ABI_MINOR, ModEntry, layout};
use serde::{Deserialize, Serialize};
use std::any::type_name;
use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::process::Command;

pub(super) const PATH: &str = "crates/codex-modloader-abi/abi-snapshot.json";

#[derive(Deserialize, Serialize)]
pub(super) struct Snapshot {
    abi_major: u32,
    abi_minor: u32,
    cm_major: u32,
    entry: String,
    structs: BTreeMap<String, Struct>,
    enums: BTreeMap<String, BTreeMap<String, u32>>,
}

#[derive(Deserialize, PartialEq, Serialize)]
struct Struct {
    size: usize,
    align: usize,
    fields: Vec<Field>,
}

#[derive(Deserialize, PartialEq, Serialize)]
struct Field {
    name: String,
    offset: usize,
    size: usize,
    ty: String,
}

fn git(root: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = Command::new("git").args(args).current_dir(root).output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .to_owned()
            .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

impl Snapshot {
    pub(super) fn current() -> Result<Self, Box<dyn Error>> {
        let structs = layout::STRUCTS
            .iter()
            .map(|ty| {
                let fields = ty.fields.iter().map(|field| Field {
                    name: field.name.into(),
                    offset: field.offset,
                    size: field.size,
                    ty: (field.type_name)().into(),
                });
                (
                    ty.name.into(),
                    Struct {
                        size: ty.size,
                        align: ty.align,
                        fields: fields.collect(),
                    },
                )
            })
            .collect();
        let enums = layout::ENUMS
            .iter()
            .map(|ty| {
                let values = ty.values.iter().map(|&(name, value)| (name.into(), value));
                (ty.name.into(), values.collect())
            })
            .collect();
        Ok(Self {
            abi_major: ABI_MAJOR,
            abi_minor: ABI_MINOR,
            cm_major: env!("CARGO_PKG_VERSION_MAJOR").parse()?,
            entry: type_name::<ModEntry>().into(),
            structs,
            enums,
        })
    }

    pub(super) fn at(root: &Path, base: &str) -> Result<Option<Self>, Box<dyn Error>> {
        let revision = format!("{base}^{{commit}}");
        let sha = git(
            root,
            &["rev-parse", "--verify", "--end-of-options", &revision],
        )?;
        let sha = sha.trim();
        if git(root, &["ls-tree", "--full-tree", sha, "--", PATH])?.is_empty() {
            return Ok(None);
        }
        let json = git(root, &["show", &format!("{sha}:{PATH}")])?;
        Ok(Some(serde_json::from_str(&json)?))
    }

    fn first_break(&self, old: &Self) -> Option<String> {
        if self.entry != old.entry {
            return Some("cm_mod_entry 的签名已改动".into());
        }
        for (name, previous) in &old.structs {
            let Some(current) = self.structs.get(name) else {
                return Some(format!("结构 {name} 已删除"));
            };
            for (index, field) in previous.fields.iter().enumerate() {
                if current.fields.get(index) != Some(field) {
                    return Some(format!("{name}.{} 已删除、移动或改动", field.name));
                }
            }
            if current.align != previous.align
                || current.size < previous.size
                || (current.fields.len() == previous.fields.len() && current.size != previous.size)
            {
                return Some(format!("结构 {name} 的大小或对齐已改动"));
            }
            if let Some(field) = current.fields.get(previous.fields.len())
                && field.offset < previous.size
            {
                return Some(format!("{name}.{} 落在旧结构的末尾填充内", field.name));
            }
        }
        for (name, previous) in &old.enums {
            let Some(current) = self.enums.get(name) else {
                return Some(format!("枚举 {name} 已删除"));
            };
            for (variant, value) in previous {
                if current.get(variant) != Some(value) {
                    return Some(format!("{name}::{variant} 已删除或改动"));
                }
            }
        }
        None
    }

    pub(super) fn check_compatibility(&self, old: &Self) -> Result<(), Box<dyn Error>> {
        if let Some(change) = self.first_break(old) {
            if old.abi_major.checked_add(1) != Some(self.abi_major)
                || old.cm_major.checked_add(1) != Some(self.cm_major)
            {
                return Err(format!("ABI 快照不兼容，{change}；ABI 和 CM 主版本均须加 1").into());
            }
        } else if self.structs != old.structs || self.enums != old.enums {
            if self.abi_major != old.abi_major
                || old.abi_minor.checked_add(1) != Some(self.abi_minor)
            {
                return Err("ABI 快照仅有追加，须保持主版本并将次版本加 1".into());
            }
        } else if (self.abi_major, self.abi_minor) < (old.abi_major, old.abi_minor) {
            return Err("ABI 版本不能回退".into());
        }
        Ok(())
    }
}
