// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod rejections;
mod snapshot;

use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

const HEADER: &str = "crates/codex-modloader-abi/include/cm_mod.h";

struct Generated<'a> {
    root: &'a Path,
    header: Vec<u8>,
    manifest: Vec<u8>,
    tables: String,
}

pub(crate) fn run(root: &Path, args: &[String]) -> Result<(), Box<dyn Error>> {
    let (check, base) = match args {
        [] => (false, None),
        [check] if check == "--check" => (true, None),
        [check, flag, base] if check == "--check" && flag == "--base" => {
            (true, Some(base.as_str()))
        }
        _ => return Err("用法 cargo xtask gen [--check [--base <提交>]]".into()),
    };

    let abi = root.join("crates/codex-modloader-abi");
    let mut header = Vec::new();
    cbindgen::Builder::new()
        .with_crate(&abi)
        .with_config(cbindgen::Config::from_file(abi.join("cbindgen.toml"))?)
        .generate()?
        .write(&mut header);
    let current = snapshot::Snapshot::current()?;
    let schema = Command::new(env!("CARGO"))
        .current_dir(root)
        .args([
            "run",
            "--quiet",
            "--locked",
            "-p",
            "cm-runtime",
            "--features",
            "schema",
            "--bin",
            "cm-manifest-schema",
            "--",
            "--bundle",
        ])
        .output()?;
    if !schema.status.success() {
        return Err(format!(
            "清单 schema 生成失败\n{}",
            String::from_utf8_lossy(&schema.stderr)
        )
        .into());
    }
    let (schema, tables): (serde_json::Value, String) = serde_json::from_slice(&schema.stdout)?;
    let mut manifest = serde_json::to_vec_pretty(&schema)?;
    manifest.push(b'\n');
    let generated = Generated {
        root,
        header,
        manifest,
        tables,
    };
    generated.apply(root, &current, check, base)?;
    if let Some(base) = base {
        rejections::run(&generated, base, &current)?;
    }
    Ok(())
}

impl Generated<'_> {
    fn apply(
        &self,
        output: &Path,
        current: &snapshot::Snapshot,
        check: bool,
        base: Option<&str>,
    ) -> Result<(), Box<dyn Error>> {
        let mut json = serde_json::to_vec_pretty(current)?;
        json.push(b'\n');
        for (name, expected) in [
            (HEADER, self.header.as_slice()),
            (snapshot::PATH, json.as_slice()),
            ("schemas/mod.schema.json", self.manifest.as_slice()),
            ("docs/extensions.md", self.tables.as_bytes()),
        ] {
            let path = output.join(name);
            if check {
                let actual = fs::read_to_string(&path).unwrap_or_default();
                if actual.replace("\r\n", "\n").as_bytes() != expected {
                    let path = path.display();
                    return Err(format!("{path} 已过期，请运行 cargo xtask gen").into());
                }
            } else {
                let parent = path.parent().expect("生成物有父目录");
                fs::create_dir_all(parent)?;
                let mut file = tempfile::NamedTempFile::new_in(parent)?;
                file.write_all(expected)?;
                file.persist(path)?;
            }
        }
        if let Some(base) = base
            && let Some(previous) = snapshot::Snapshot::at(self.root, base)?
        {
            current.check_compatibility(&previous)?;
        }
        Ok(())
    }
}
