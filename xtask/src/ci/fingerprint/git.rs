// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 默认分支只读取锁定提交的 Git 对象。绝不在候选目录运行 Cargo 或构建脚本。
use super::*;
use crate::ci::plan::candidate::is_sha;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::process::Stdio;

fn snapshot(root: &Path, sha: &str) -> Result<(Sources, toml::Table)> {
    if !is_sha(sha) {
        return Err("需要完整源码提交".into());
    }
    let ls = capture(command(root, "git").args(["ls-tree", "--full-tree", "-r", "-z", sha]))?;
    let mut ids = tempfile::tempfile()?;
    let mut names = Vec::new();
    for line in std::str::from_utf8(&ls.stdout)?.split_terminator('\0') {
        let (header, path) = line.split_once('\t').ok_or("Git 树缺少路径")?;
        let mut parts = header.split(' ');
        if !matches!(parts.next(), Some("100644" | "100755"))
            || parts.next() != Some("blob")
            || path.contains(['\\', '\n', '\r'])
            || relative(Path::new(path)).as_deref() != Some(path)
        {
            return Err(format!("不支持的源码对象 {path}").into());
        }
        let id = parts.next().filter(|id| is_sha(id)).ok_or("无效对象编号")?;
        writeln!(ids, "{id}")?;
        names.push((path, id));
    }
    ids.rewind()?;
    let mut child = command(root, "git")
        .args(["cat-file", "--batch"])
        .stdin(ids)
        .stdout(Stdio::piped())
        .spawn()?;
    let mut reader = BufReader::new(child.stdout.take().ok_or("无法读取 Git 对象")?);
    let result = read_tree(names, &mut reader);
    drop(reader);
    let status = child.wait()?;
    if result.is_ok() && !status.success() {
        return Err("Git 对象读取失败".into());
    }
    result
}

fn read_tree<'a>(
    names: Vec<(&'a str, &'a str)>,
    reader: &mut impl BufRead,
) -> Result<(Sources, toml::Table)> {
    let mut tree = Sources::default();
    let mut workspace = None;
    for (path, id) in names {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let size = header
            .trim_end()
            .strip_prefix(&format!("{id} blob "))
            .ok_or("Git 对象身份变化")?
            .parse::<u64>()?;
        let mut limited = reader.by_ref().take(size);
        if path.ends_with(".rs") || path.ends_with("Cargo.toml") {
            let mut contents = String::new();
            limited.read_to_string(&mut contents)?;
            tree.files.insert(path.into(), sha(contents.as_bytes()));
            if path == "Cargo.toml" {
                workspace = Some(toml::from_str(&contents)?);
            } else if let Some(dir) = path.strip_suffix("/Cargo.toml") {
                tree.manifests
                    .insert(dir.into(), toml::from_str(&contents)?);
            } else if path.ends_with(".rs") {
                tree.extra.insert(path.into(), Extra::parse(&contents));
            }
        } else {
            let mut hash = Sha256::new();
            io::copy(&mut limited, &mut hash)?;
            tree.files
                .insert(path.into(), format!("{:x}", hash.finalize()));
        }
        let mut end = [0];
        if limited.limit() != 0 || reader.read_exact(&mut end).is_err() || end != [b'\n'] {
            return Err(format!("Git 对象不完整 {path}").into());
        }
    }
    Ok((tree, workspace.ok_or("源码缺少工作区")?))
}

// 只推导仓库支持的 Cargo 目标形式。执行端枚举有差异时不接受缺失或额外目标。
fn targets(tree: &Sources, workspace: &toml::Table) -> Result<Vec<(Unit, String)>> {
    let mut units = vec![(Unit::Host, "crates/cm-codex".into())];
    for dir in tree
        .manifests
        .keys()
        .filter(|dir| dir.starts_with("tests/mods/") && dir.split('/').count() == 3)
    {
        units.push((
            Unit::Mod {
                name: dir.rsplit('/').next().unwrap().into(),
            },
            dir.clone(),
        ));
    }
    let members = workspace
        .get("workspace")
        .and_then(|t| t.get("members"))
        .and_then(toml::Value::as_array)
        .ok_or("缺少工作区成员")?;
    for member in members {
        let dir = member.as_str().ok_or("无效工作区路径")?;
        let manifest = tree.manifests.get(dir).ok_or("缺少成员清单")?;
        let package = manifest
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
            .ok_or("包名缺失")?;
        let mut add = |kind: &str, target: String| {
            units.push((
                Unit::Test {
                    package: package.into(),
                    target: target.clone(),
                    kind_name: kind.into(),
                },
                dir.into(),
            ));
            if package == "cargo-cm" && kind == "test" && target == "author" {
                units.push((Unit::AuthorCli, dir.into()));
            }
        };
        if tree.files.contains_key(&format!("{dir}/src/lib.rs")) {
            let lib = manifest.get("lib");
            let kind = if lib
                .and_then(|v| v.get("proc-macro"))
                .and_then(toml::Value::as_bool)
                == Some(true)
            {
                "proc-macro"
            } else {
                "lib"
            };
            let name = lib
                .and_then(|v| v.get("name"))
                .and_then(toml::Value::as_str)
                .map_or_else(|| package.replace('-', "_"), String::from);
            add(kind, name);
        }
        if tree.files.contains_key(&format!("{dir}/src/main.rs")) {
            add("bin", package.into());
        }
        let prefix = format!("{dir}/tests/");
        for path in tree.files.keys() {
            let Some(name) = path
                .strip_prefix(&prefix)
                .and_then(|p| p.strip_suffix(".rs"))
            else {
                continue;
            };
            let name = name.strip_suffix("/main").unwrap_or(name);
            if !name.contains('/') {
                add("test", name.into());
            }
        }
    }
    Ok(units)
}

pub(in crate::ci) fn expected(root: &Path, revision: &str) -> Result<Value> {
    let (tree, workspace) = snapshot(root, revision)?;
    let mut inputs = json!({});
    let mut runtime = BTreeSet::new();
    for (unit, dir) in targets(&tree, &workspace)? {
        let fp = tree.unit(unit, &dir, &Files::new())?;
        if matches!(
            fp.unit,
            Unit::Test { .. } | Unit::AuthorCli | Unit::Mod { .. }
        ) {
            for path in fp.files.keys() {
                if let Some(extra) = tree.extra.get(path) {
                    runtime.extend(extra.runtime.iter().cloned());
                }
            }
        }
        let key = fp.unit.key();
        if inputs.get(&key).is_some() {
            return Err("编译目标重名".into());
        }
        inputs[key] = json!({"files":fp.files,"dir":dir,"unit":fp.unit,
            "profile":fp.inputs["profile"],"recipe":fp.inputs["recipe"],"unknown":fp.unknown});
    }
    let mut execution = Files::new();
    let mut author = Files::new();
    for (path, value) in &tree.files {
        // xtask 的集成测试在运行时读取这些脚本、导入模块、策略和回放夹具。
        let test_input =
            path.starts_with("xtask/src/ci/") && (path.ends_with(".py") || path.ends_with(".json"));
        if matches!(
            path.as_str(),
            "Cargo.toml"
                | "upstream.toml"
                | ".config/nextest.toml"
                | "xtask/src/ci/rust_tests.rs"
                | "xtask/src/ci/tools.rs"
                | "examples/mods/translate/mod.toml"
                | "examples/mods/translate/src/lib.rs"
        ) || test_input
            || path.starts_with("integration/codex/tests/") && path.ends_with(".py")
        {
            execution.insert(path.clone(), value.clone());
        }
        if matches!(path.as_str(), "Cargo.toml" | "Cargo.lock")
            || ["crates/", "tests/support/", "xtask/", "templates/"]
                .iter()
                .any(|p| path.starts_with(p))
        {
            author.insert(path.clone(), value.clone());
        }
    }
    Ok(
        json!({"sha":revision,"version":VERSION,"units":inputs,"execution":execution,"runtime":runtime,"author":sha(&serde_json::to_vec(&author)?)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_objects_are_read_without_running_the_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (name, input) in [
            ("Cargo.toml", "[workspace]\nmembers=['one']"),
            ("one/Cargo.toml", "[package]\nname='one'"),
            ("one/build.rs", r#"fn main() { panic!("must not run"); }"#),
            ("one/src/lib.rs", "const OLD: usize = 1;"),
            ("one/tests/separate.rs", "#[test] fn ok(){}"),
            ("xtask/src/ci/test_flow.py", "assert False"),
            ("xtask/src/ci/fixtures/input.json", "{}"),
            ("docs/test_flow.py", "assert True"),
            ("crates/cm-codex/Cargo.toml", "[package]\nname='cm-codex'"),
            ("crates/cm-codex/src/lib.rs", "fn real(){}"),
        ] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, input).unwrap();
        }
        let git = |args: &[&str]| capture(command(root, "git").args(args)).unwrap();
        git(&["init", "--quiet"]);
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ]);
        let commit = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout).unwrap();
        fs::write(root.join("one/src/lib.rs"), "changed").unwrap();
        fs::write(root.join("xtask/src/ci/test_flow.py"), "changed").unwrap();
        let result = expected(root, commit.trim()).unwrap();
        let scripts = &result["execution"];
        assert_eq!(scripts["xtask/src/ci/test_flow.py"], sha(b"assert False"));
        assert_eq!(scripts["xtask/src/ci/fixtures/input.json"], sha(b"{}"));
        assert!(scripts.get("docs/test_flow.py").is_none());
        let targets = &result["units"];
        assert_eq!(targets.as_object().unwrap().len(), 3);
        let lib = &targets["test-one-lib-one"];
        assert_eq!(
            lib["files"]["one/src/lib.rs"],
            sha(b"const OLD: usize = 1;")
        );
        assert_eq!(lib["unknown"], json!(["one/build.rs"]));
        assert!(lib["files"].get("one/tests/separate.rs").is_none());
        assert!(expected(root, "HEAD").is_err());
    }
}
