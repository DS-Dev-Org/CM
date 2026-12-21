// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod forbidden;
mod host_ci;

pub(crate) fn audit_host(root: &Path) -> Result<(), Box<dyn Error>> {
    let mut issues = Vec::new();
    host_ci::check(root, &mut issues)?;
    issues.sort();
    if !issues.is_empty() {
        return Err(issues.join("\n").into());
    }
    Ok(())
}

use serde_json::Value;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

const ATTRIBUTION: &str =
    "// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。";
const MPL_START: &str = "// This Source Code Form is subject to the terms of the Mozilla Public";

fn allowed_edge(from: &str, to: &str, kind: &str) -> bool {
    match kind {
        "normal" => matches!(
            (from, to),
            ("cm-codex", "cm-cli")
                | ("codex-modloader", "codex-modloader-macros")
                | ("cm-cli" | "cargo-cm", "cm-runtime")
                | (
                    "cm-runtime" | "codex-modloader" | "xtask",
                    "codex-modloader-abi"
                )
        ),
        "dev" => (from, to) == ("cm-runtime", "cm-test-support"),
        _ => false,
    }
}

fn expected_license(name: &str) -> Option<&'static str> {
    match name {
        "cm-runtime" | "cm-cli" | "cm-codex" | "cargo-cm" | "xtask" => Some("MPL-2.0"),
        "codex-modloader-abi"
        | "codex-modloader"
        | "codex-modloader-macros"
        | "cm-test-support" => Some("Apache-2.0"),
        _ => None,
    }
}

fn rust_files(
    directory: &Path,
    visit: &mut impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() && entry.file_name() != "target" {
            rust_files(&path, visit)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            visit(&path)?;
        }
    }
    Ok(())
}

fn metadata(root: &Path) -> Result<Value, Box<dyn Error>> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }

    Ok(serde_json::from_slice(&output.stdout)?)
}

pub(crate) fn run(root: &Path) -> Result<(), Box<dyn Error>> {
    let empty = tempfile::tempdir()?;
    for (name, bytes) in [
        ("Cargo.toml", include_str!("empty-workspace.toml")),
        ("rust-toolchain.toml", include_str!("empty-toolchain.toml")),
    ] {
        fs::write(empty.path().join(name), bytes)?;
    }
    let old = metadata(empty.path())?;
    for field in ["packages", "workspace_members"] {
        if old[field] != serde_json::json!([]) {
            return Err(format!("空工作区的 {field} 异常").into());
        }
    }
    println!("8f1eabab1e49d0cb57109d82a6ea0f5e01808934 cargo metadata --no-deps {old}");

    let metadata = metadata(root)?;
    let packages = metadata["packages"].as_array().ok_or("缺少 Cargo 包清单")?;
    let mut issues = Vec::new();
    for package in packages {
        let name = package["name"].as_str().ok_or("缺少 Cargo 包名")?;
        let path = Path::new(package["manifest_path"].as_str().ok_or("缺少包清单路径")?);
        let directory = path.parent().ok_or("缺少包目录")?;
        let relative = path.strip_prefix(root).unwrap_or(path);
        if name == "codex-modloader-macros"
            && !package["targets"].as_array().is_some_and(|targets| {
                targets
                    .iter()
                    .any(|t| t["kind"] == serde_json::json!(["proc-macro"]))
            })
        {
            issues.push(format!(
                "{}: SDK 声明宏必须是 proc-macro",
                relative.display()
            ));
        }
        for dependency in package["dependencies"].as_array().ok_or("缺少包依赖")? {
            if dependency["path"].is_null() {
                continue;
            }
            let target = dependency["name"].as_str().ok_or("缺少依赖包名")?;
            let kind = dependency["kind"].as_str().unwrap_or("normal");
            if !allowed_edge(name, target, kind) {
                issues.push(format!(
                    "{}: {name} → {target}（{kind}）超出允许的依赖方向",
                    relative.display()
                ));
            }
        }

        let license = expected_license(name);
        if let Some(expected) = license
            && package["license"].as_str() != Some(expected)
        {
            issues.push(format!("{}: {name} 应使用 {expected}", relative.display()));
        }
        if package["publish"]
            .as_array()
            .is_none_or(|values| !values.is_empty())
            && package["description"]
                .as_str()
                .is_none_or(|value| !value.contains("not an official OpenAI project"))
        {
            issues.push(format!("{}: 缺少非官方项目声明", relative.display()));
        }

        rust_files(directory, &mut |file| {
            let contents = fs::read_to_string(file)?;
            let relative = file.strip_prefix(root).unwrap_or(file);
            if license == Some("MPL-2.0")
                && (!contents.starts_with(MPL_START)
                    || !contents.lines().take(4).any(|line| line == ATTRIBUTION))
            {
                issues.push(format!("{}: 缺少 MPL-2.0 文件头或署名", relative.display()));
            }
            if relative != Path::new("xtask/src/lint/forbidden.rs") {
                forbidden::check(relative, &contents, &mut issues);
            }
            Ok(())
        })?;
    }
    host_ci::check(root, &mut issues)?;
    if !issues.is_empty() {
        issues.sort();
        return Err(issues.join("\n").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::allowed_edge;

    #[test]
    fn fixture_edge_is_only_allowed_for_dev_dependencies() {
        assert!(allowed_edge("cm-runtime", "cm-test-support", "dev"));
        assert!(!allowed_edge("cm-runtime", "cm-test-support", "normal"));
        assert!(!allowed_edge("cm-runtime", "cm-test-support", "build"));
        assert!(allowed_edge("cm-cli", "cm-runtime", "normal"));
        assert!(allowed_edge(
            "codex-modloader",
            "codex-modloader-macros",
            "normal"
        ));
        assert!(!allowed_edge(
            "codex-modloader-macros",
            "cm-runtime",
            "normal"
        ));
        assert!(!allowed_edge("codex-modloader", "cm-runtime", "normal"));
    }
}
