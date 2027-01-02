// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! M1-01 临时补验。浅检出没有两个违规提交，按原差异重建后先核对 Git blob。

use super::snapshot::{PATH, Snapshot};
use super::{Generated, HEADER};
use serde_json::{Value, json};
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

const ORIGINAL: &str = "f988edb5d754eed3323a508f1b7f1c90cb80f9d8";
const APPEND: &str = "30ccda34240c1a5953710c8bb54055ce59f95f39";
const CHANGE: &str = "7cbb3e3a35443a9d7b705321174f60b292c7957c";
const CHECKER: &str = "e4f940d410471e6d1ba073531d149fa90c65b175";
const BASE_BLOB: &str = "f6b985cbbf83d798d730a550f0d4527268575cc8";
const APPEND_BLOB: &str = "20a7e7ec4a123e6e377f1a4e02e0e447c1250727";
const CHANGE_BLOB: &str = "9514b9f9d0535c348c3a120682a3f60856686864";
const OLD_HEADER: &str = "348257ed08463db39a2bc5b53c564276d04acc70";
const NEW_HEADER: &str = "7f24392935e9a86533019b70a105a7302080f68a";
const MINOR: &str = "ABI 快照仅有追加，须保持主版本并将次版本加 1";
const BREAK: &str = concat!(
    "ABI 快照不兼容，MouseEvent.scroll_x 已删除、移动或改动；",
    "ABI 和 CM 主版本均须加 1",
);

fn verify_blob(dir: &Path, args: &[&str], expected: &str) -> Result<(), Box<dyn Error>> {
    let output = Command::new("git").current_dir(dir).args(args).output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let actual = std::str::from_utf8(&output.stdout)?.trim();
    if actual != expected {
        return Err(format!("git {args:?} 得到 {actual}，预期 {expected}").into());
    }
    println!("M1-01 git {args:?} blob={actual}");
    Ok(())
}

fn reject(
    case: &str,
    result: Result<(), Box<dyn Error>>,
    expected: &str,
) -> Result<(), Box<dyn Error>> {
    let Err(error) = result else {
        return Err(format!("gen --check 错误接受了 {case}").into());
    };
    if error.to_string() != expected {
        return Err(format!("{case} 拒绝原因不符，得到 {error}，预期 {expected}").into());
    }
    println!("M1-01 {case} 已按预期拒绝，{error}");
    Ok(())
}

pub(super) fn run(
    generated: &Generated<'_>,
    base: &str,
    current: &Snapshot,
) -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let check = |snapshot: &Snapshot| generated.apply(dir, snapshot, true, Some(base));
    let save = |value: &Value| -> Result<Snapshot, Box<dyn Error>> {
        let snapshot = serde_json::from_value(value.clone())?;
        generated.apply(dir, &snapshot, false, None)?;
        Ok(snapshot)
    };
    let snapshot_blob = ["hash-object", "--no-filters", PATH];
    let header_blob = ["hash-object", "--no-filters", HEADER];
    let checker = ["hash-object", "--no-filters", "xtask/src/gen/snapshot.rs"];

    println!("M1-01 gen --check --base {base} 对照 {ORIGINAL}");
    verify_blob(generated.root, &checker, CHECKER)?;
    let revision = format!("{base}:{PATH}");
    let resolve = ["rev-parse", "--verify", "--end-of-options", &revision];
    verify_blob(generated.root, &resolve, BASE_BLOB)?;
    generated.apply(dir, current, false, None)?;
    verify_blob(dir, &snapshot_blob, BASE_BLOB)?;
    let original: Value = serde_json::from_slice(&fs::read(dir.join(PATH))?)?;

    let header = dir.join(HEADER);
    let text = std::str::from_utf8(&generated.header)?;
    let stale = text.replacen("#define MAX_RESOURCES 64\n\n", "", 1);
    fs::write(&header, stale)?;
    verify_blob(dir, &header_blob, OLD_HEADER)?;
    let expected = format!("{} 已过期，请运行 cargo xtask gen", header.display());
    reject("2.1 旧头文件", check(current), &expected)?;
    generated.apply(dir, current, false, None)?;
    verify_blob(dir, &header_blob, NEW_HEADER)?;
    check(current)?;
    println!("M1-01 2.1 重新生成 cm_mod.h 后通过");

    println!("M1-01 2.3 {APPEND} 追加 ModApi.fixture_tail");
    let mut append = original.clone();
    let api = &mut append["structs"]["ModApi"];
    api["size"] = json!(56);
    let fields = api["fields"].as_array_mut().ok_or("缺少 ModApi 字段")?;
    let tail = json!({"name": "fixture_tail", "offset": 48, "size": 8, "ty": "u64"});
    fields.push(tail);
    let candidate = save(&append)?;
    verify_blob(dir, &snapshot_blob, APPEND_BLOB)?;
    reject("2.3 追加未升次版本", check(&candidate), MINOR)?;
    append["abi_minor"] = json!(1);
    check(&save(&append)?)?;
    println!("M1-01 2.3 {APPEND} ABI 1.0 → 1.1 后通过");

    println!("M1-01 2.3 {CHANGE} MouseEvent.scroll_x 同宽改型 i32 → u32");
    let mut change = original;
    let fields = change["structs"]["MouseEvent"]["fields"]
        .as_array_mut()
        .ok_or("缺少 MouseEvent 字段")?;
    let scroll = fields
        .iter_mut()
        .find(|field| field["name"] == "scroll_x")
        .ok_or("缺少 scroll_x")?;
    scroll["ty"] = json!("u32");
    let candidate = save(&change)?;
    verify_blob(dir, &snapshot_blob, CHANGE_BLOB)?;
    reject("2.3 改型未升主版本", check(&candidate), BREAK)?;
    change["abi_major"] = json!(2);
    reject("2.3 仅升 ABI 主版本", check(&save(&change)?), BREAK)?;
    change["abi_major"] = json!(1);
    change["cm_major"] = json!(1);
    reject("2.3 仅升 CM 主版本", check(&save(&change)?), BREAK)?;
    change["abi_major"] = json!(2);
    check(&save(&change)?)?;
    println!("M1-01 2.3 {CHANGE} ABI 1 → 2、CM 0 → 1 后通过");
    Ok(())
}
