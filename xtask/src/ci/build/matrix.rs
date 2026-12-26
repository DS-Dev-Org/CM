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

pub(in crate::ci) fn verify_matrix(source: &Path, platform: &Platform) -> Result {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    crate::ci::tools::prepare_nextest(source, platform)?;
    let tool = crate::ci::tools::nextest(source);
    let dest = crate::ci::tools::nextest(root);
    fs::create_dir_all(dest.parent().unwrap())?;
    fs::copy(&tool, &dest)?;
    fs::copy(tool.with_extension("sha256"), dest.with_extension("sha256"))?;
    put(
        root,
        ".config/nextest.toml",
        &fs::read_to_string(source.join("examples/mods/.config/nextest.toml"))?,
    )?;
    put(
        root,
        "xtask/src/ci/nextest.py",
        &fs::read_to_string(source.join("xtask/src/ci/nextest.py"))?,
    )?;
    put(
        root,
        "xtask/src/ci/environment.py",
        include_str!("../environment.py"),
    )?;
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
    let plan = json!({"schema":2,"purpose":"pr","reuse":"auto","cache":{"write":false},
        "source":{"pr":13,"repository":"DS-Dev-Org/CM","base_ref":"fixture","sha":"b".repeat(40)},
        "pipeline":"standard","platform":platform.name,"environment":platform.test_environment(),
        "worker":{"branch":"ci-test","sha":"a".repeat(40)}});
    verify_groups(source, root, &upstream, platform, &available, &plan)?;
    let mut index = super::artifacts::Index {
        version: 1,
        run_id: 15,
        environment: serde_json::Value::Null,
        attempt: 1,
        plan: plan.clone(),
        programs: programs::Programs::new(),
        required: available.keys().cloned().collect(),
    };
    for program in available.values() {
        index.stage(root, program)?;
    }
    let staged = root.join("target/verified");
    fs::create_dir_all(&staged)?;
    fs::rename(root.join("target/ci-upload/15-1"), staged.join("15"))?;
    fs::write(
        staged.join("sources.json"),
        serde_json::to_vec(&json!({"reason":"verified",
            "sources":[{"id":31,"run":15,"attempt":1,"sha":"b".repeat(40),"digest":format!("sha256:{}","d".repeat(64))}]
        }))?,
    )?;
    let units = fingerprint::inventory(root, platform, "none", Some(&upstream))?;
    for item in available.values() {
        fs::remove_file(item.path(root)?)?;
    }
    let mut report = json!({});
    let mut next = plan.clone();
    next["purpose"] = json!("push");
    if !super::artifacts::verified(root, &units, &mut report, &next, &staged)?.is_empty() {
        return Err("正式任务消费了 PR 产物".into());
    }
    next = plan.clone();
    next["source"]["pr"] = json!(66);
    if super::artifacts::verified(root, &units, &mut report, &next, &staged).is_ok() {
        return Err("跨 PR 恢复".into());
    }
    next = plan.clone();
    next["pipeline"] = json!("mbx");
    if super::artifacts::verified(root, &units, &mut report, &next, &staged).is_ok() {
        return Err("标准与 mbx 混用".into());
    }
    let inputs = staged.join("15/programs.json");
    let original = fs::read(&inputs)?;
    let key = "test-unit-lib-unit";
    for field in ["file", "sha256"] {
        let mut broken: serde_json::Value = serde_json::from_slice(&original)?;
        broken["programs"][key][field] = json!("../../wrong");
        fs::write(&inputs, serde_json::to_vec(&broken)?)?;
        if super::artifacts::verified(root, &units, &mut report, &plan, &staged).is_ok() {
            return Err(format!("未拒绝 {field}").into());
        }
    }
    let mut legacy: serde_json::Value = serde_json::from_slice(&original)?;
    legacy["programs"][key]
        .as_object_mut()
        .unwrap()
        .remove("nextest");
    fs::write(&inputs, serde_json::to_vec(&legacy)?)?;
    let legacy = super::artifacts::verified(root, &units, &mut report, &plan, &staged)?;
    programs::assemble(
        root,
        &upstream,
        platform,
        Cache::None,
        &mut report,
        &units,
        legacy,
    )?;
    if report["compile_counts"] != json!({"host":0,"mod-a":0,"mod-b":0,"test-unit-lib-unit":1})
        || report["test_misses"][key].is_null()
    {
        return Err("旧清单没有按单元补建".into());
    }
    println!("legacy {}", report["compile_counts"]);
    fs::write(&inputs, original)?;
    next = plan;
    next["source"]["sha"] = json!("c".repeat(40));
    let restored = super::artifacts::verified(root, &units, &mut report, &next, &staged)?;
    if restored.len() != units.len() {
        return Err("未完整恢复".into());
    }
    programs::assemble(
        root,
        &upstream,
        platform,
        Cache::None,
        &mut report,
        &units,
        restored,
    )?;
    if report["compile_counts"]
        .as_object()
        .is_none_or(|items| items.values().any(|count| count != 0))
    {
        return Err("恢复后错误重编".into());
    }
    super::finish_sccache(root, platform, &mut report)?;
    if report["sccache"]["reason"] != "all_programs_restored" {
        return Err("全量恢复不应查询或关闭 sccache 服务".into());
    }
    save_report(root, &report)?;
    println!(
        "verified artifact restore: {} units, zero builds",
        units.len()
    );
    programs::run(root, platform, &mut report)?;
    let path = root.join(super::nextest::BINARIES);
    fs::write(path, b"{}")?;
    if super::nextest::verify(root, &report).is_ok() {
        return Err("接受了被改写的执行清单".into());
    }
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

fn verify_groups(
    source: &Path,
    root: &Path,
    upstream: &Path,
    platform: &Platform,
    programs: &programs::Programs,
    plan: &serde_json::Value,
) -> Result {
    use super::artifacts::{Index, verified};
    let units = fingerprint::inventory(root, platform, "none", Some(upstream))?;
    let mut production = plan.clone();
    production["schema"] = json!(3);
    production["role"] = json!("produce");
    production["scope"] = json!("a".repeat(64));
    production["worker"]["sha256"] = json!("c".repeat(64));
    production["worker"]["repository"] = json!("fixture/build");
    let mut index = Index {
        version: 1,
        run_id: 21,
        environment: serde_json::Value::Null,
        attempt: 1,
        plan: production.clone(),
        programs: programs::Programs::new(),
        required: programs.keys().cloned().collect(),
    };
    for item in programs.values() {
        index.stage(root, item)?;
    }
    capture(
        command(root, if cfg!(windows) { "python" } else { "python3" })
            .args(["-I", "-B"])
            .arg(source.join("xtask/src/ci/bundles.py"))
            .arg("target/ci-upload/21-1")
            .env("GITHUB_RUN_ID", "21")
            .env("GITHUB_RUN_ATTEMPT", "1")
            .env("GITHUB_OUTPUT", root.join("target/group-output"))
            .env("CM_PLAN", production.to_string()),
    )?;
    let mut acceptance = production.clone();
    acceptance["role"] = json!("accept");
    acceptance["source"]["pr"] = json!(51);
    acceptance["source"]["sha"] = json!("e".repeat(40));
    let staging = root.join("target/verified-groups");
    fs::create_dir_all(&staging)?;
    let mut origins = Vec::new();
    let mut files = Vec::new();
    for (i, group) in ["rust-core", "mod-a", "mod-b", "host"].iter().enumerate() {
        let id = 90 + i;
        let folder = root.join("target/ci-upload/groups-21-1").join(group);
        let data: Index = serde_json::from_slice(&fs::read(folder.join("programs.json"))?)?;
        if data.version != 2
            || data.programs.len() != 1
            || (i == 0 && data.programs.contains_key("host"))
        {
            return Err("恢复了无关程序".into());
        }
        let mut selected = json!({});
        for (key, p) in data.programs {
            selected[key] =
                json!({"fingerprint":p.fingerprint.digest,"sha256":p.sha256,"size":p.size});
        }
        fs::rename(&folder, staging.join(id.to_string()))?;
        let digest = format!("sha256:{id:064x}");
        origins.push(
            json!({"id":id,"run":21,"attempt":1,"digest":digest,"name":group,
            "source":production["source"]["sha"],"worker":production["worker"]["sha"],
            "template":production["worker"]["sha256"],"programs":selected}),
        );
        files.push(
            json!({"id":id,"run":21,"attempt":1,"digest":digest,"sha":production["source"]["sha"]}),
        );
    }
    acceptance["origins"] = json!(origins);
    let pending = staging.join("sources.json");
    let write = |count: usize| {
        fs::write(
            &pending,
            json!({"reason":"verified","sources":&files[..count]}).to_string(),
        )
    };
    write(1)?;
    let mut report = json!({"role":"accept"});
    let single = verified(root, &units, &mut report, &acceptance, &staging)?;
    if single.len() != 1
        || !single.contains_key("test-unit-lib-unit")
        || programs::assemble(
            root,
            upstream,
            platform,
            Cache::None,
            &mut report,
            &units,
            single,
        )
        .is_ok()
        || report.get("compiler_runs").is_some()
    {
        return Err("验收缺项时启动了编译".into());
    }
    write(4)?;
    let library = staging.join("91/mod-a.bin");
    let mut bytes = fs::read(&library)?;
    bytes[0] ^= 1;
    fs::write(&library, &bytes)?;
    let problem = verified(root, &units, &mut report, &acceptance, &staging).unwrap_err();
    if !problem.to_string().contains("mod-a") || report.get("compiler_runs").is_some() {
        return Err("替换动态库没有在执行前拒绝".into());
    }
    bytes[0] ^= 1;
    fs::write(&library, bytes)?;
    let mut foreign = acceptance.clone();
    foreign["pipeline"] = json!("mbx");
    if verified(root, &units, &mut report, &foreign, &staging).is_ok() {
        return Err("允许跨流水线使用程序".into());
    }
    for key in ["digest", "worker", "template", "source"] {
        let mut forged = acceptance.clone();
        forged["origins"][0][key] = json!("forged");
        if verified(root, &units, &mut report, &forged, &staging).is_ok() {
            return Err(format!("未拒绝错误的 {key}").into());
        }
    }
    let mut report = json!({"role":"accept"});
    let available = verified(root, &units, &mut report, &acceptance, &staging)?;
    crate::ci::environment::prepare(root, platform, "standard", false, &mut report)?;
    programs::assemble(
        root,
        upstream,
        platform,
        Cache::None,
        &mut report,
        &units,
        available,
    )?;
    if report["compiler_runs"] != json!([]) {
        return Err("验收错误启动了编译".into());
    }
    if report["program_libraries"]
        .as_object()
        .is_none_or(|libraries| {
            libraries.len() != 4 || libraries.values().any(|value| !value.is_array())
        })
    {
        return Err("临时项目未取得程序导入表".into());
    }
    println!(
        "CM import check {} us {}",
        report["import_us"], report["program_libraries"]
    );
    save_report(root, &report)?;
    programs::run(root, platform, &mut report)?;
    println!("verified grouped restore: 4 origins, zero builds, one fresh test");
    Ok(())
}

/// 用实际工作区构建全量清单。随后只恢复作者测试与其 CLI，旧的绝对路径必须失效。
pub(in crate::ci) fn verify_move(source: &Path, platform: &Platform) -> Result {
    use super::nextest;
    use crate::ci::fingerprint::Unit;
    // Windows 默认 TEMP 可能含 8.3 短名称，搬迁后仍需通过原生完整路径校验。
    let temp = match super::windows_temp(platform)? {
        Some(dir) => dir,
        None => tempfile::tempdir()?,
    };
    let before = temp.path().join("before");
    let after = temp.path().join("after");
    let files = capture(command(source, "git").args([
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ]))?;
    for name in std::str::from_utf8(&files.stdout)?.split_terminator('\0') {
        let dest = before.join(name);
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::copy(source.join(name), dest)?;
    }
    let units = fingerprint::inventory(source, platform, "none", None)?;
    let tools = Path::new("target-xtask/ci-tools");
    let file = format!(
        "cargo-nextest-{}-{}.tar.gz",
        crate::ci::tools::NEXTEST_VERSION,
        platform.sccache_target
    );
    let archive = source.join(tools).join(&file);
    if archive.is_file() {
        fs::create_dir_all(before.join(tools))?;
        fs::copy(archive, before.join(tools).join(file))?;
    }
    crate::ci::tools::prepare_nextest(&before, platform)?;
    let cargo = nextest::cargo_metadata(&before)?;
    let tests = units
        .iter()
        .filter(|fp| matches!(fp.unit, Unit::Test { .. }))
        .collect::<Vec<_>>();
    let mut programs = programs::Programs::new();
    for batch in super::batches::plan(&tests, tests.len()).into_values() {
        let files = nextest::compile(
            &before,
            platform,
            Cache::None,
            &cargo,
            &batch,
            &mut json!({}),
        )?;
        for fp in batch {
            let key = fp.unit.key();
            let p = programs::Program::record(&before, fp.clone(), &files[&key])?;
            programs.insert(key, p);
        }
    }
    let helper = units
        .iter()
        .find(|fp| fp.unit == Unit::AuthorCli)
        .ok_or("缺少作者程序")?;
    let path = before
        .join("target/ci-workspace")
        .join(nextest::author_binary());
    programs.insert(
        helper.unit.key(),
        programs::Program::record(&before, helper.clone(), &path)?,
    );
    let mut report = json!({});
    nextest::compose(&before, platform, &cargo, &programs, &mut report)?;
    println!("full targets {}", report["nextest_inputs"]["targets"]);
    let mut index = super::artifacts::Index {
        version: 1,
        run_id: 1,
        environment: serde_json::Value::Null,
        attempt: 1,
        plan: json!({"platform":platform.name}),
        programs: programs::Programs::new(),
        required: programs.keys().cloned().collect(),
    };
    for program in programs.values() {
        index.stage(&before, program)?;
    }
    let result = capture(
        command(&before, if cfg!(windows) { "python" } else { "python3" }).args([
            "-I",
            "-B",
            "xtask/src/ci/bundles.py",
            "target/ci-upload/1-1",
            "--measure",
        ]),
    )?;
    println!("{}", std::str::from_utf8(&result.stdout)?);
    for key in ["test-cm-runtime-test-settings", "test-xtask-bin-xtask"] {
        let full = programs.get(key).ok_or("缺少跨包特性对照目标")?;
        let single = nextest::compile(
            &before,
            platform,
            Cache::None,
            &cargo,
            &[&full.fingerprint],
            &mut json!({}),
        )?;
        if fingerprint::hash_file(&single[key])? != full.sha256 {
            return Err(format!("完整构建与单项补建的程序不一致 {key}").into());
        }
        println!("package scope {key} {}", full.sha256);
    }
    programs.retain(|key, _| matches!(key.as_str(), "test-cargo-cm-test-author" | "aux-cargo-cm"));
    let author = &programs["test-cargo-cm-test-author"].fingerprint;
    let single = nextest::compile(
        &before,
        platform,
        Cache::None,
        &cargo,
        &[author],
        &mut json!({}),
    )?;
    if single.len() != 1 {
        return Err("单独构建额外生成了目标".into());
    }
    // 作者程序和测试必须成对取自最后一次编译。
    let current = programs::Program::record(&before, author.clone(), &single[&author.unit.key()])?;
    programs.insert(author.unit.key(), current);
    programs.insert(
        helper.unit.key(),
        programs::Program::record(&before, helper.clone(), &path)?,
    );
    fs::rename(&before, &after)?;
    let old = after.join("target/ci-workspace");
    fs::rename(&old, temp.path().join("removed"))?;
    for p in programs.values() {
        let file = p.path(&after)?;
        fs::create_dir_all(file.parent().unwrap())?;
        fs::copy(
            temp.path().join("removed").join(file.strip_prefix(&old)?),
            &file,
        )?;
    }
    let cargo = nextest::cargo_metadata(&after)?;
    nextest::compose(&after, platform, &cargo, &programs, &mut report)?;
    nextest::verify(&after, &report)?;
    report["programs"] = json!({});
    let mut mixed = programs.clone();
    mixed.get_mut("aux-cargo-cm").unwrap().restored = Some(json!({"run":27}));
    if nextest::filter(&after, &mut mixed, &mut report).is_ok() {
        return Err("接受了跨运行的作者程序".into());
    }
    let mut broken = programs.clone();
    broken.get_mut("aux-cargo-cm").unwrap().sha256 = "0".repeat(64);
    if nextest::compose(&after, platform, &cargo, &broken, &mut report).is_ok() {
        return Err("接受了摘要不符的作者程序".into());
    }
    for path in [
        "target/ci-workspace/debug/../debug/cargo-cm",
        "target/ci-workspace/debug/other",
    ] {
        let mut swapped = programs.clone();
        swapped.get_mut("aux-cargo-cm").unwrap().file = path.into();
        if swapped["aux-cargo-cm"].verify(&after).is_ok() {
            return Err("错误接受越界或未登记的辅助程序".into());
        }
    }
    let mut prior = programs.clone();
    for program in prior.values_mut() {
        program.restored = Some(json!({"run": 1, "attempt": 1}));
    }
    let meta = prior
        .get_mut("test-cargo-cm-test-author")
        .unwrap()
        .nextest
        .as_mut()
        .unwrap();
    meta["unit"]["nextest"] = json!("0.9.151");
    meta["digest"] = json!(fingerprint::sha(&serde_json::to_vec(&meta["unit"])?));
    nextest::filter(&after, &mut prior, &mut report)?;
    nextest::compose(&after, platform, &cargo, &prior, &mut report)?;
    nextest::verify(&after, &report)?;
    let lock = after.join("Cargo.lock");
    let saved = temp.path().join("Cargo.lock");
    fs::rename(&lock, &saved)?;
    if nextest::author_helper(&after, platform, &prior).is_ok() || lock.exists() {
        return Err("恢复作者程序时未使用锁定依赖".into());
    }
    fs::rename(saved, lock)?;
    let cli = nextest::author_helper(&after, platform, &prior)?.ok_or("恢复后缺少作者程序")?;
    crate::ci::rust_tests::worker(
        &after,
        platform,
        &[
            "--cargo-metadata",
            nextest::CARGO,
            "--binaries-metadata",
            nextest::BINARIES,
        ],
        Some(&cli),
        &mut report,
    )?;
    println!("author relocation {}", report["rust_tests"][0]["counts"]);
    Ok(())
}
