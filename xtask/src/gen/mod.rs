// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod snapshot;

use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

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
    let mut json = serde_json::to_vec_pretty(&current)?;
    json.push(b'\n');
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
    for (path, expected) in [
        (abi.join("include/cm_mod.h"), header),
        (root.join(snapshot::PATH), json),
        (root.join("schemas/mod.schema.json"), manifest),
        (root.join("docs/extensions.md"), tables.into_bytes()),
    ] {
        if check {
            let actual = fs::read_to_string(&path).unwrap_or_default();
            if actual.replace("\r\n", "\n").as_bytes() != expected {
                return Err(format!("{} 已过期，请运行 cargo xtask gen", path.display()).into());
            }
        } else {
            let parent = path.parent().expect("生成物有父目录");
            fs::create_dir_all(parent)?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            file.write_all(&expected)?;
            file.persist(path)?;
        }
    }
    if let Some(base) = base
        && let Some(previous) = snapshot::Snapshot::at(root, base)?
    {
        current.check_compatibility(&previous)?;
    }
    Ok(())
}
