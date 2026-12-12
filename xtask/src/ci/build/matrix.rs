// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 由维护者显式运行的小型 Cargo 工程。只测准备阶段，绝不在 test/smoke 中编译。
use serde_json::json;
use std::fs;
use std::path::Path;

use super::{Cache, Platform, Result, programs, save_report};
use crate::ci::{capture, command, fingerprint};

fn put(root: &Path, file: &str, data: &str) -> Result {
    let file = root.join(file);
    fs::create_dir_all(file.parent().ok_or("缺少目录")?)?;
    fs::write(file, data)?;
    Ok(())
}

pub(in crate::ci) fn verify_matrix(platform: &Platform) -> Result {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let upstream = root.join("target/upstream/codex/codex-rs");
    capture(command(root, "git").args(["init", "--quiet"]))?;
    put(root, ".gitignore", "/target/\n")?;
    put(
        root,
        "Cargo.toml",
        "[workspace]\nmembers=['unit']\nexclude=['crates/abi','crates/sdk','crates/cm-codex','tests/mods/a','tests/mods/b']\nresolver='3'\n",
    )?;
    let toolchain = include_str!("../../../../rust-toolchain.toml");
    put(root, "rust-toolchain.toml", toolchain)?;
    put(&upstream, "rust-toolchain.toml", toolchain)?;
    for (path, name, extra) in [
        ("crates/abi", "abi", ""),
        ("crates/sdk", "sdk", "[dependencies]\nabi={path='../abi'}"),
        (
            "crates/cm-codex",
            "fixture_host",
            "[dependencies]\nabi={path='../abi'}",
        ),
        ("unit", "unit", "[dependencies]\nabi={path='../crates/abi'}"),
        (
            "tests/mods/a",
            "a",
            "[lib]\ncrate-type=['cdylib']\n[dependencies]\nsdk={path='../../../crates/sdk'}\n[workspace]",
        ),
        (
            "tests/mods/b",
            "b",
            "[lib]\ncrate-type=['cdylib']\n[dependencies]\nsdk={path='../../../crates/sdk'}\n[workspace]",
        ),
    ] {
        let folder = root.join(path);
        put(
            &folder,
            "Cargo.toml",
            &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n{extra}\n"),
        )?;
        put(&folder, "src/lib.rs", "pub fn example()->u8 { 1 }\n")?;
    }
    put(
        root,
        "unit/src/lib.rs",
        r#"
#[test]
fn runs_in_its_own_directory_with_prebuilt_mod() {
    let cwd=std::env::current_dir().unwrap();
    assert!(cwd.ends_with("unit"));
    let mods=std::path::PathBuf::from(std::env::var_os("CM_TEST_MODS_TARGET_DIR").unwrap());
    let library=format!("{}a{}",std::env::consts::DLL_PREFIX,std::env::consts::DLL_SUFFIX);
    assert!(mods.join("debug").join(library).is_file());
}
"#,
    )?;
    put(
        &upstream,
        "Cargo.toml",
        "[workspace]\n[package]\nname='codex-cli'\nversion='0.1.0'\nedition='2024'\n[[bin]]\nname='cm'\npath='src/main.rs'\n[dependencies]\nfixture_host={path='../../../../crates/cm-codex'}\n",
    )?;
    put(
        &upstream,
        "src/main.rs",
        "fn main() { println!(\"{}\",fixture_host::example()); }\n",
    )?;
    for folder in [
        root.to_owned(),
        upstream.clone(),
        root.join("tests/mods/a"),
        root.join("tests/mods/b"),
    ] {
        capture(command(&folder, "cargo").args(["generate-lockfile", "--offline"]))?;
    }

    let mut available = programs::Programs::new();
    for (file, expected) in [
        ("initial", [1, 1, 1, 1]),
        ("integration/codex/tests/model_io.py", [0, 0, 0, 0]),
        ("tests/mods/a/src/lib.rs", [0, 1, 0, 0]),
        ("crates/sdk/src/lib.rs", [0, 1, 1, 0]),
        ("crates/abi/src/lib.rs", [1, 1, 1, 1]),
        ("crates/cm-codex/src/lib.rs", [1, 0, 0, 0]),
    ] {
        if file.ends_with(".rs") {
            put(root, file, "pub fn example()->u8 { 2 }\n")?;
        } else if file.ends_with(".py") {
            put(root, file, "assert True\n")?;
        }
        let units = fingerprint::inventory(root, platform, "none", Some(&upstream))?;
        let mut report = json!({});
        programs::assemble(
            root,
            &upstream,
            platform,
            Cache::None,
            &mut report,
            &units,
            available,
        )?;
        save_report(root, &report)?;
        let counts = ["host", "mod-a", "mod-b", "test-unit-lib-unit"]
            .map(|id| report["compile_counts"][id].as_u64().unwrap_or(u64::MAX));
        println!("{file} {counts:?}");
        if counts != expected {
            return Err(format!("编译次数异常 {file}，预期 {expected:?}").into());
        }
        available = programs::load(root)?;
    }
    programs::run(root, platform)?;
    let program = available.get("mod-b").ok_or("缺少测试 mod")?.path(root)?;
    fs::write(&program, b"changed")?;
    if programs::load(root).is_ok() {
        return Err("错误接受改写后的程序".into());
    }
    fs::remove_file(program)?;
    if programs::load(root).is_ok() {
        return Err("错误接受缺失的程序".into());
    }
    Ok(())
}
