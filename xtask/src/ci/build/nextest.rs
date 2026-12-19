// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 归档仅携带可移植的单元信息。用本轮 Cargo 图重建路径，不接受旧运行的搜索目录。
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::{Value, json};

use super::programs::{Program, Programs};
use super::{Cache, Platform, Result, capture, command, tools};
use crate::ci::fingerprint::{self, Fingerprint, Unit, hash_file};

pub(super) const TARGET: &str = "target/ci-workspace";
pub(super) const CARGO: &str = "target/ci-cargo.json";
pub(super) const BINARIES: &str = "target/ci-binaries.json";
const AUTHOR: &str = "test-cargo-cm-test-author";

pub(super) fn author_binary() -> String {
    format!("debug/cargo-cm{}", env::consts::EXE_SUFFIX)
}

pub(super) fn author_helper(
    root: &Path,
    platform: &Platform,
    programs: &Programs,
) -> Result<Option<PathBuf>> {
    let Some(cli) = programs.get("aux-cargo-cm") else {
        return Ok(None);
    };
    let path = cli.verify(root)?;
    if cli.restored.is_some() {
        // 恢复可执行文件不会填充 Cargo 源码缓存。作者测试在离线模式下生成并测试模板。
        let mut fetch = command(root, "cargo");
        tools::test_environment(root, platform, &mut fetch)?;
        crate::ci::run_command(fetch.args([
            "fetch",
            "--locked",
            "--target",
            platform.target().unwrap_or(platform.host),
        ]))?;
    }
    Ok(Some(path))
}

pub(super) fn valid_path(target: &str, file: &str) -> bool {
    let prefix = format!("{TARGET}/debug/deps/{}-", target.replace('-', "_"));
    file.strip_prefix(&prefix)
        .and_then(|s| s.strip_suffix(env::consts::EXE_SUFFIX))
        .is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn identity(fp: &Fingerprint) -> Result<String> {
    let Unit::Test {
        package,
        target,
        kind_name,
    } = &fp.unit
    else {
        return Err("缺少 Rust 测试目标".into());
    };
    Ok(match kind_name.as_str() {
        "lib" | "proc-macro" => package.clone(),
        "test" => format!("{package}::{target}"),
        "bin" => format!("{package}::bin/{target}"),
        _ => return Err(format!("未支持的测试目标 {kind_name}").into()),
    })
}

pub(super) fn descriptor(root: &Path, p: &Program) -> Result<Value> {
    let fp = &p.fingerprint;
    let Unit::Test { package, .. } = &fp.unit else {
        return Err("清单中混入非测试程序".into());
    };
    let helper = if fp.unit.key() == AUTHOR {
        let path = author_binary();
        Some(json!({"path":path,"sha256":hash_file(&root.join(TARGET).join(&path))?}))
    } else {
        None
    };
    let data = json!({"version":1,"nextest":tools::NEXTEST_VERSION,
        "package":{"name":package,"dir":fp.dir},"target":fp.unit,"binary":identity(fp)?,
        "features":fp.inputs["features"],"platform":fp.inputs["platform"],"path":p.file,
        "sha256":p.sha256,"size":p.size,"libraries":[],"helper":helper});
    Ok(json!({"unit":data,"digest":fingerprint::sha(&serde_json::to_vec(&data)?)}))
}

// 归档记录生产时的执行器。当前版本只参与本次执行身份，逐字段重建旧描述并复核摘要。
fn same_descriptor(root: &Path, p: &Program, previous: &Value) -> Result<bool> {
    let version = previous["unit"]["nextest"]
        .as_str()
        .ok_or("缺少 nextest 版本")?;
    if version.is_empty() || version.len() > 64 {
        return Err("无效 nextest 版本".into());
    }
    let mut expected = descriptor(root, p)?;
    expected["unit"]["nextest"] = json!(version);
    expected["digest"] = json!(fingerprint::sha(&serde_json::to_vec(&expected["unit"])?));
    Ok(expected == *previous)
}

pub(super) fn filter(root: &Path, programs: &mut Programs, report: &mut Value) -> Result {
    let mut legacy = Vec::new();
    for (key, p) in programs.iter() {
        if matches!(p.fingerprint.unit, Unit::Test { .. }) {
            match &p.nextest {
                None => legacy.push(key.clone()),
                Some(meta) if !same_descriptor(root, p, meta)? => {
                    return Err(format!("不符的 nextest 单元或摘要 {key}").into());
                }
                _ => {}
            }
        } else if p.nextest.is_some() {
            return Err("非测试程序含 nextest 数据".into());
        }
    }
    for key in legacy {
        programs.remove(&key);
        report["test_misses"][key] = json!("legacy: missing nextest metadata");
    }
    if let (Some(test), Some(cli)) = (programs.get(AUTHOR), programs.get("aux-cargo-cm")) {
        if test.restored != cli.restored
            || test.nextest.as_ref().unwrap()["unit"]["helper"]["sha256"] != cli.sha256
        {
            return Err("作者测试与辅助程序来源或摘要不一致".into());
        }
    } else {
        programs.remove(AUTHOR);
        programs.remove("aux-cargo-cm");
    }
    Ok(())
}

pub(super) fn cargo_metadata(root: &Path) -> Result<Value> {
    let output = capture(
        command(root, "cargo")
            .args(["metadata", "--no-deps", "--locked", "--format-version=1"])
            .env("CARGO_TARGET_DIR", root.join(TARGET)),
    )?;
    let cargo: Value = serde_json::from_slice(&output.stdout)?;
    if Path::new(
        cargo["workspace_root"]
            .as_str()
            .ok_or("缺少 Cargo 工作区")?,
    ) != root
    {
        return Err("Cargo 工作区与检出目录不符".into());
    }
    Ok(cargo)
}

fn row(root: &Path, cargo: &Value, fp: &Fingerprint, path: &Path) -> Result<Value> {
    let Unit::Test {
        package,
        target,
        kind_name,
    } = &fp.unit
    else {
        return Err("缺少测试目标".into());
    };
    let manifest = root.join(&fp.dir).join("Cargo.toml");
    let pkg = cargo["packages"]
        .as_array()
        .ok_or("缺少包")?
        .iter()
        .find(|p| {
            p["name"] == *package
                && p["manifest_path"]
                    .as_str()
                    .is_some_and(|path| Path::new(path) == manifest)
        })
        .ok_or("包身份与 Cargo 清单不符")?;
    if !manifest.canonicalize()?.starts_with(root.canonicalize()?)
        || !pkg["targets"]
            .as_array()
            .ok_or("缺少目标")?
            .iter()
            .any(|t| t["test"] == true && t["name"] == *target && t["kind"][0] == *kind_name)
    {
        return Err("工作区目录、测试目标或类型不符".into());
    }
    Ok(
        json!({"binary-id":identity(fp)?,"binary-name":target,"package-id":pkg["id"],
        "kind":kind_name,"binary-path":path,"build-platform":if kind_name=="proc-macro"{"host"}else{"target"}}),
    )
}

fn helpers(binaries: &Value) -> Value {
    let mut extra = json!({});
    if let Some(id) = binaries["cargo-cm::author"]["package-id"].as_str() {
        extra[id] = json!([{"name":"cargo-cm","kind":"bin-exe","path":author_binary(),"build-platform":"target"}]);
    }
    extra
}

fn check_links(target: &Path, meta: &Value) -> Result {
    // 当前工作区只静态链接构建脚本产物。新动态依赖必须先纳入单元校验后才允许执行。
    for item in meta["linked-paths"].as_array().ok_or("缺少链接目录")? {
        let dir = target
            .join(item.as_str().ok_or("链接目录无效")?)
            .canonicalize()?;
        if !dir.starts_with(target.join("debug/build").canonicalize()?) {
            return Err("链接目录越界".into());
        }
        for file in fs::read_dir(dir)? {
            let name = file?.file_name().to_string_lossy().to_lowercase();
            if name.ends_with(".dll")
                || name.ends_with(".dylib")
                || name.ends_with(".so")
                || name.contains(".so.")
            {
                return Err(format!("未登记的动态库 {name}").into());
            }
        }
    }
    Ok(())
}

pub(super) fn compile(
    root: &Path,
    platform: &Platform,
    mode: Cache,
    cargo: &Value,
    selected: &[&Fingerprint],
    report: &mut Value,
) -> Result<BTreeMap<String, PathBuf>> {
    let target = root.join(TARGET);
    let mut cmd = super::batches::command(root, platform, mode, selected, cargo)?;
    let mut keys = selected.iter().map(|fp| fp.unit.key()).collect::<Vec<_>>();
    if keys.iter().any(|key| key == AUTHOR) {
        keys.push(Unit::AuthorCli.key());
    }
    let output = super::meter::launch(root, report, keys, cmd.stdout(Stdio::piped()))?;
    let data: Value = serde_json::from_slice(&output.stdout)?;
    let meta = &data["rust-build-meta"];
    let binaries = &data["rust-binaries"];
    let extra = helpers(binaries);
    if binaries
        .as_object()
        .is_none_or(|v| v.len() != selected.len())
        || Path::new(meta["target-directory"].as_str().ok_or("无目标目录")?) != target
        || meta["platforms"]["host"]["platform"]["triple"]
            != platform.target().unwrap_or(platform.host)
        || meta["non-test-binaries"] != extra
    {
        return Err("编译清单与选择的测试目标、架构或辅助程序不符".into());
    }
    check_links(&target, meta)?;
    let mut result = BTreeMap::new();
    for fp in selected {
        let item = &binaries[identity(fp)?];
        let file = PathBuf::from(item["binary-path"].as_str().ok_or("缺少程序路径")?);
        if row(root, cargo, fp, &file)? != *item {
            return Err(format!("测试身份不符 {:?}", fp.unit).into());
        }
        result.insert(fp.unit.key(), file);
    }
    Ok(result)
}

pub(super) fn compose(
    root: &Path,
    platform: &Platform,
    cargo: &Value,
    programs: &Programs,
    report: &mut Value,
) -> Result {
    let mut binaries = json!({});
    for p in programs
        .values()
        .filter(|p| matches!(p.fingerprint.unit, Unit::Test { .. }))
    {
        let id = identity(&p.fingerprint)?;
        if binaries.get(&id).is_some()
            || !same_descriptor(root, p, p.nextest.as_ref().ok_or("缺少测试单元")?)?
        {
            return Err(format!("测试目标缺少元数据或重名 {id}").into());
        }
        binaries[&id] = row(root, cargo, &p.fingerprint, &p.verify(root)?)?;
    }
    if programs.contains_key(AUTHOR) != programs.contains_key("aux-cargo-cm") {
        return Err("作者辅助程序与测试不配套".into());
    }
    if let Some(cli) = programs.get("aux-cargo-cm") {
        cli.verify(root)?;
    }
    let target = root.join(TARGET);
    let triple =
        json!({"triple":platform.target().unwrap_or(platform.host),"target-features":"unknown"});
    let mut rustc = command(root, "rustc");
    tools::test_environment(root, platform, &mut rustc)?;
    let libdir = capture(rustc.args(["--print", "target-libdir"]))?;
    let libdir = std::str::from_utf8(&libdir.stdout)?.trim();
    let data = json!({"rust-binaries":binaries,"rust-build-meta":{
        "target-directory":target,"build-directory":target,"base-output-directories":["debug"],
        "non-test-binaries":helpers(&binaries),"linked-paths":[],"build-script-out-dirs":{},"build-script-info":{},
        "platforms":{"host":{"platform":triple,"libdir":{"status":"available","path":libdir}},"targets":[]},
        "target-platforms":[triple],"target-platform":null}});
    fs::write(root.join(CARGO), serde_json::to_vec(cargo)?)?;
    fs::write(root.join(BINARIES), serde_json::to_vec(&data)?)?;
    report["nextest_inputs"] = json!({"cargo":hash_file(&root.join(CARGO))?,
        "binaries":hash_file(&root.join(BINARIES))?,"version":tools::NEXTEST_VERSION,
        "targets":binaries.as_object().unwrap().keys().collect::<Vec<_>>()});
    Ok(())
}

pub(super) fn verify(root: &Path, report: &Value) -> Result {
    for (name, path) in [("cargo", CARGO), ("binaries", BINARIES)] {
        if report["nextest_inputs"][name] != hash_file(&root.join(path))? {
            return Err(format!("nextest 输入摘要不符 {path}").into());
        }
    }
    Ok(())
}
