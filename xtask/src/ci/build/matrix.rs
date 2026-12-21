// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 由维护者显式运行的小型 Cargo 工程。只测准备阶段，绝不在 test/smoke 中编译。
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::path::Path;

use super::artifacts::{Index, verified};
use super::{Cache, Platform, Result, programs, save_report};
use crate::ci::{capture, command, fingerprint};

const TEST: &str = "test-unit-lib-unit";
const AUTHOR: &str = "test-cargo-cm-test-author";
const CLI: &str = "aux-cargo-cm";
const CONFIG: &str = ".config/nextest.toml";
const EVIDENCE: &str = "target/restore-evidence";

fn put(root: &Path, file: &str, data: &str) -> Result {
    let file = root.join(file);
    fs::create_dir_all(file.parent().ok_or("缺少目录")?)?;
    fs::write(file, data)?;
    Ok(())
}

fn plan(platform: &Platform) -> Value {
    json!({"schema":2,"purpose":"pr","reuse":"auto","cache":{"write":false},
        "source":{"pr":13,"repository":"DS-Dev-Org/CM","base_ref":"fixture","sha":"b".repeat(40)},
        "pipeline":"standard","platform":platform.name,"environment":platform.test_environment(),
        "worker":{"branch":"ci-test","sha":"a".repeat(40)}})
}

// 运行编号只标识隔离夹具的生产批次。摘要来自该批次实际暂存的索引和程序。
fn stage(
    root: &Path,
    staging: &Path,
    run: u64,
    plan: &Value,
    programs: &programs::Programs,
) -> Result<Value> {
    let mut index = Index {
        version: 1,
        run_id: run,
        environment: Value::Null,
        attempt: 1,
        plan: plan.clone(),
        programs: programs::Programs::new(),
        required: programs.keys().cloned().collect(),
    };
    for program in programs.values() {
        index.stage(root, program)?;
    }
    let folder = staging.join(run.to_string());
    fs::create_dir_all(staging)?;
    fs::rename(root.join(format!("target/ci-upload/{run}-1")), &folder)?;
    let digest = fingerprint::hash_file(&folder.join("programs.json"))?;
    let keys = index.programs.keys().collect::<Vec<_>>();
    println!("fixture run={run}/1 index_sha256={digest} units={keys:?}");
    Ok(
        json!({"id":run+100,"run":run,"attempt":1,"sha":plan["source"]["sha"],
        "digest":format!("sha256:{digest}")}),
    )
}

fn sources(staging: &Path, origins: &[Value]) -> Result {
    let catalog = json!({"reason":"verified","sources":origins});
    let data = serde_json::to_vec(&catalog)?;
    fs::write(staging.join("sources.json"), data)?;
    Ok(())
}

fn reject<T>(case: &str, result: Result<T>, expected: &str) -> Result {
    let Err(error) = result else {
        return Err(format!("未拒绝 {case}").into());
    };
    if error.to_string() != expected {
        return Err(format!("{case} 拒绝原因不符，得到 {error}，预期 {expected}").into());
    }
    println!("M1-11 4.3 校验阶段拒绝 {case}，{error}");
    Ok(())
}

fn record(source: &Path, case: &str, result: &Value) -> Result {
    let dir = source.join(EVIDENCE).join(case);
    fs::create_dir_all(&dir)?;
    let data = serde_json::to_vec_pretty(result)?;
    fs::write(dir.join("result.json"), &data)?;
    println!("{case} result_sha256={}", fingerprint::sha(&data));
    Ok(())
}

// 只导出本次成功执行的原始 JUnit 和可复核字段。完整环境及临时目录留在夹具内。
fn execute(
    source: &Path,
    root: &Path,
    platform: &Platform,
    case: &str,
    report: &mut Value,
) -> Result {
    save_report(root, report)?;
    programs::run(root, platform, report)?;
    let run = &report["rust_tests"][0];
    let expected = if case == "move" {
        json!([
            [
                "cargo-cm::author",
                "commands_and_portable_package",
                "selected"
            ],
            ["cargo-cm::author", "invoke_native", "selected"],
            [
                "cargo-cm::author",
                "new_test_pack_update_and_rejections",
                "selected"
            ],
            ["cargo-cm::author", "template_without_nextest", "selected"],
            [
                "cargo-cm::author",
                "tool_errors_do_not_fall_back",
                "selected"
            ]
        ])
    } else {
        json!([[
            "unit",
            "runs_in_its_own_directory_with_prebuilt_mod",
            "selected"
        ]])
    };
    let junit = run["junit"].as_str().ok_or("缺少本轮 JUnit")?;
    let sha = fingerprint::sha(junit.as_bytes());
    for path in [root, source] {
        let text = path.to_string_lossy();
        if junit.contains(text.as_ref()) || junit.contains(&text.replace('\\', "/")) {
            return Err("报告含工作区绝对路径，拒绝导出".into());
        }
    }
    if run["selection"] != expected
        || run["counts"]["passed"] != expected.as_array().unwrap().len()
        || run["starts"] != 1
        || run["retries"] != 0
        || run["sha256"] != sha
        || run["config_sha256"] != fingerprint::hash_file(&root.join(CONFIG))?
    {
        return Err(format!("{case} 实际执行记录与预期不符").into());
    }
    let binaries = &run["inputs"]["binaries"];
    let programs = &report["programs"];
    if case == "move" {
        if binaries["cargo-cm::author"] != programs[AUTHOR]["sha256"]
            || binaries[CLI] != programs[CLI]["sha256"]
        {
            return Err("作者用例没有使用本次恢复的程序".into());
        }
    } else if binaries["unit"] != programs[TEST]["sha256"] {
        return Err("小型工程执行了其他测试程序".into());
    }
    let result = json!({
        "case":case, "platform":platform.name, "candidate":env::var("GITHUB_SHA").ok(),
        "evidence":run["evidence"], "uuid":run["uuid"], "sha256":sha,
        "selection":run["selection"], "counts":run["counts"], "starts":run["starts"],
        "retries":run["retries"], "exit":run["exit"], "fingerprint":run["fingerprint"],
        "config_sha256":run["config_sha256"], "nextest":report["nextest_inputs"]["version"],
        "binaries":binaries, "mods":run["inputs"]["mods"], "fixture_programs":programs,
        "compile_counts":report["compile_counts"], "test_misses":report["test_misses"],
        "sccache":report["sccache"]["reason"], "manifest_sha256":report["manifest_sha256"]
    });
    println!(
        "{case} uuid={} junit_sha256={sha} counts={} binaries={binaries}",
        run["uuid"], run["counts"]
    );
    record(source, case, &result)?;
    put(source, &format!("{EVIDENCE}/{case}/junit.xml"), junit)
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
    let config = fs::read_to_string(source.join("examples/mods").join(CONFIG))?;
    put(root, CONFIG, &config)?;
    for module in [
        "nextest",
        "environment",
        "author_deps",
        "measurements",
        "timeline",
        "resources",
    ] {
        let path = format!("xtask/src/ci/{module}.py");
        put(root, &path, &fs::read_to_string(source.join(&path))?)?;
    }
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
    let mut rows = Vec::new();
    let ids = ["host", "mod-a", "mod-b", TEST];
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
        let counts = &report["compile_counts"];
        let counts = ids.map(|id| counts[id].as_u64().unwrap_or(u64::MAX));
        let runs = report["compiler_runs"].as_array().ok_or("缺少编译记录")?;
        let mut started = Vec::new();
        for run in runs {
            if run["status"] != "passed" || run["exit"] != 0 {
                return Err(format!("{file} 编译未成功").into());
            }
            started.push(run["units"].clone());
        }
        let launches = ids.map(|id| {
            let unit = json!([id]);
            started.iter().filter(|keys| **keys == unit).count()
        });
        println!("M1-05 3.2 {file} {ids:?} counts={counts:?} launches={started:?}");
        if counts != expected
            || launches.map(|n| n as u64) != expected
            || launches.iter().sum::<usize>() != runs.len()
        {
            return Err(format!("编译次数异常 {file}，预期 {expected:?}").into());
        }
        available = programs::load(root)?;
        let row = json!({"change":file,"compile_counts":report["compile_counts"],
            "launches":started,"manifest_sha256":report["manifest_sha256"],
            "programs":report["programs"]});
        rows.push(row);
    }
    let matrix = json!({"platform":platform.name,"fixture":"small-workspace","rows":rows});
    record(source, "preparation", &matrix)?;
    let plan = plan(platform);
    verify_groups(source, root, &upstream, platform, &available, &plan)?;
    let staged = root.join("target/verified");
    available.get_mut(TEST).ok_or("缺少测试程序")?.nextest = None;
    let old = stage(root, &staged, 15, &plan, &available)?;
    sources(&staged, std::slice::from_ref(&old))?;
    let units = fingerprint::inventory(root, platform, "none", Some(&upstream))?;
    for item in available.values() {
        fs::remove_file(item.path(root)?)?;
    }
    let mut report = json!({});
    let mut next = plan.clone();
    next["purpose"] = json!("push");
    if !verified(root, &units, &mut report, &next, &staged)?.is_empty() {
        return Err("正式任务消费了 PR 产物".into());
    }
    next = plan.clone();
    next["source"]["pr"] = json!(66);
    reject(
        "跨 PR 13 → 66",
        verified(root, &units, &mut report, &next, &staged),
        "不能使用此来源的测试程序",
    )?;
    next = plan.clone();
    next["pipeline"] = json!("mbx");
    reject(
        "standard → mbx",
        verified(root, &units, &mut report, &next, &staged),
        "不能使用此来源的测试程序",
    )?;
    let inputs = staged.join("15/programs.json");
    let original = fs::read(&inputs)?;
    for (field, bad, reason) in [
        ("file", json!("../../wrong"), "测试程序路径越界"),
        (
            "sha256",
            json!("0".repeat(64)),
            "恢复文件校验失败 test-unit-lib-unit",
        ),
    ] {
        let mut broken: Value = serde_json::from_slice(&original)?;
        broken["programs"][TEST][field] = bad;
        fs::write(&inputs, serde_json::to_vec(&broken)?)?;
        let attempt = verified(root, &units, &mut report, &plan, &staged);
        reject(field, attempt, reason)?;
    }
    fs::write(&inputs, original)?;
    let mut report = json!({});
    let legacy = verified(root, &units, &mut report, &plan, &staged)?;
    // 删除已校验但缺少 nextest 元数据的旧文件，防止 Cargo 直接沿用它。
    fs::remove_file(legacy[TEST].verify(root)?)?;
    programs::assemble(
        root,
        &upstream,
        platform,
        Cache::None,
        &mut report,
        &units,
        legacy,
    )?;
    let launches = report["compiler_runs"].as_array().ok_or("缺少编译记录")?;
    if report["compile_counts"] != json!({"host":0,"mod-a":0,"mod-b":0,"test-unit-lib-unit":1})
        || report["test_misses"][TEST] != "legacy: missing nextest metadata"
        || launches.len() != 1
        || launches[0]["units"] != json!([TEST])
    {
        return Err("旧清单没有按单元补建".into());
    }
    println!(
        "M1-11 4.2 legacy {} {}",
        report["test_misses"], report["compile_counts"]
    );
    execute(source, root, platform, "legacy", &mut report)?;
    let upgraded = programs::load(root)?;
    let mut producer = plan.clone();
    producer["source"]["sha"] = json!("c".repeat(40));
    let fresh = stage(root, &staged, 16, &producer, &upgraded)?;
    let index: Index = serde_json::from_slice(&fs::read(staged.join("16/programs.json"))?)?;
    let meta = index.programs.get(TEST).and_then(|p| p.nextest.as_ref());
    let meta = meta.ok_or("未生成 nextest 单元")?;
    if index.programs.len() != 1 || meta["unit"]["version"] != 1 {
        return Err("补建批次应只包含带 nextest 元数据的新测试程序".into());
    }
    println!("M1-11 4.2 nextest v1 digest={}", meta["digest"]);
    sources(&staged, &[fresh, old])?;
    let group = format!(
        "{config}\n[test-groups.fixture]\nmax-threads = 1\n\
         [[profile.ci.overrides]]\nfilter = 'package(=unit)'\ntest-group = 'fixture'\n"
    );
    let timeout = config.replace("30s", "31s");
    let mut runs = std::collections::BTreeSet::new();
    let mut executions = std::collections::BTreeSet::new();
    runs.insert(report["rust_tests"][0]["uuid"].to_string());
    for (case, text) in [("restored", config), ("group", group), ("timeout", timeout)] {
        put(root, CONFIG, &text)?;
        if fingerprint::inventory(root, platform, "none", Some(&upstream))? != units {
            return Err(format!("{case} 改变了编译指纹").into());
        }
        for item in upgraded.values() {
            fs::remove_file(item.path(root)?)?;
        }
        report = json!({"role":"accept"});
        let restored = verified(root, &units, &mut report, &plan, &staged)?;
        for id in ids {
            let expected = if id == TEST { 16 } else { 15 };
            let program = restored.get(id).ok_or("恢复不完整")?;
            let origin = program.restored.as_ref().ok_or("未记录程序来源")?;
            if origin["run"] != expected || program.sha256 != upgraded[id].sha256 {
                return Err(format!("{case} 恢复来源或程序摘要错误 {id}").into());
            }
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
        super::finish_sccache(root, platform, &mut report)?;
        if report["compiler_runs"] != json!([])
            || report["sccache"]["reason"] != "all_programs_restored"
            || !report["test_misses"].is_null()
        {
            return Err(format!("{case} 应完整恢复且不启动编译或 sccache").into());
        }
        execute(source, root, platform, case, &mut report)?;
        let run = &report["rust_tests"][0];
        if !runs.insert(run["uuid"].to_string())
            || !executions.insert(run["fingerprint"].to_string())
        {
            return Err(format!("{case} 沿用了旧执行证据").into());
        }
        println!(
            "M1-11 4.2 {case} origins=15/15/15/16 counts={} config={} execution={}",
            report["compile_counts"], run["config_sha256"], run["fingerprint"]
        );
    }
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
    plan: &Value,
) -> Result {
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
        let manifest = staging.join(id.to_string()).join("programs.json");
        let digest = format!("sha256:{}", fingerprint::hash_file(&manifest)?);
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
    execute(source, root, platform, "grouped", &mut report)?;
    println!("verified grouped restore: 4 origins, zero builds, one fresh test");
    Ok(())
}

/// 用实际工作区构建全量清单。随后只恢复作者测试与其 CLI，旧的绝对路径必须失效。
pub(in crate::ci) fn verify_move(source: &Path, platform: &Platform) -> Result {
    use super::nextest;
    use crate::ci::fingerprint::Unit;

    // 只给本次验证的子进程清理 PATH，不改宿主进程或 runner 上已安装的文件。
    let path = env::var_os("PATH").ok_or("缺少工具搜索路径")?;
    let mut paths = env::split_paths(&path).collect::<Vec<_>>();
    let initial = paths.len();
    let names = [
        "cargo-cm",
        "cargo-cm.exe",
        "cargo-cm.cmd",
        "cargo-cm.bat",
        "cargo-cm.com",
    ];
    paths.retain(|dir| {
        let has_cli = names.iter().any(|name| dir.join(name).is_file());
        dir.is_absolute() && !has_cli
    });
    if paths.is_empty() {
        return Err("清理后缺少工具搜索路径".into());
    }
    if paths.len() != initial {
        println!("M1-11 4.3 排除 {} 个 PATH 目录", initial - paths.len());
        let status = command(source, env::current_exe()?)
            .args(["ci", "verify-test-move", platform.name])
            .env("PATH", env::join_paths(paths)?)
            .status()?;
        if !status.success() {
            return Err(format!("清理 PATH 后的验证失败 {status}").into());
        }
        return Ok(());
    }
    println!("M1-11 4.3 检查 {initial} 个 PATH 目录，无备用 cargo-cm");
    // Windows 默认 TEMP 可能含 8.3 短名称，搬迁后的测试程序须通过原生完整路径校验。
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
    let files = nextest::compile(
        &before,
        platform,
        Cache::None,
        &cargo,
        &tests,
        &mut json!({}),
    )?;
    let mut programs = programs::Programs::new();
    for fp in tests {
        let key = fp.unit.key();
        let p = programs::Program::record(&before, fp.clone(), &files[&key])?;
        programs.insert(key, p);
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
    let mut index = Index {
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
    programs.retain(|key, _| matches!(key.as_str(), AUTHOR | CLI));
    let author = &programs[AUTHOR].fingerprint;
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
    // 单目标编译可能改变 Cargo 统一特性选取，作者程序和测试必须成对取自最后一次编译。
    let current = programs::Program::record(&before, author.clone(), &single[&author.unit.key()])?;
    programs.insert(author.unit.key(), current);
    programs.insert(
        helper.unit.key(),
        programs::Program::record(&before, helper.clone(), &path)?,
    );
    let staged = temp.path().join("verified");
    let plan = plan(platform);
    let origin = stage(&before, &staged, 17, &plan, &programs)?;
    sources(&staged, std::slice::from_ref(&origin))?;
    let pair = programs
        .values()
        .map(|p| p.fingerprint.clone())
        .collect::<Vec<_>>();
    fs::rename(&before, &after)?;
    let old = after.join(nextest::TARGET);
    fs::remove_dir_all(&old)?;
    if before.try_exists()? || old.try_exists()? {
        return Err("旧工作区或编译目录仍可用".into());
    }

    // 所有反例都在构造可执行清单前检查，不调用 nextest 枚举用例。
    let mut report = json!({"role":"accept","workspace_only":true});
    let file = staged.join("17/aux-cargo-cm.bin");
    let mut bytes = fs::read(&file)?;
    bytes[0] ^= 1;
    fs::write(&file, &bytes)?;
    let damaged = verified(&after, &pair, &mut report, &plan, &staged);
    let expected = "恢复文件校验失败 aux-cargo-cm";
    reject("辅助程序字节被改动", damaged, expected)?;
    bytes[0] ^= 1;
    fs::write(file, bytes)?;
    let restored = verified(&after, &pair, &mut report, &plan, &staged)?;
    for id in [AUTHOR, CLI] {
        let item = restored.get(id).ok_or("未完整恢复作者测试与辅助程序")?;
        if item.restored.as_ref() != Some(&origin) || item.sha256 != programs[id].sha256 {
            return Err(format!("{id} 与本轮生产记录不符").into());
        }
        let sha = &item.sha256;
        println!("M1-11 4.3 {id} restored={} sha256={sha}", item.file);
    }
    let cargo = nextest::cargo_metadata(&after)?;
    let mut mixed = restored.clone();
    mixed.get_mut(CLI).unwrap().restored = Some(json!({"run":27}));
    let attempt = nextest::filter(&after, &mut mixed, &mut report);
    let expected = "作者测试与辅助程序来源或摘要不一致";
    reject("作者程序跨批次", attempt, expected)?;
    let mut broken = restored.clone();
    broken.get_mut(CLI).unwrap().sha256 = "0".repeat(64);
    let expected = format!("程序文件或摘要不符 {}", broken[CLI].file);
    let attempt = nextest::compose(&after, platform, &cargo, &broken, &mut report);
    reject("辅助程序摘要", attempt, &expected)?;
    for path in [
        "target/ci-workspace/debug/../debug/cargo-cm",
        "target/ci-workspace/debug/other",
    ] {
        let mut swapped = restored[CLI].clone();
        swapped.file = path.into();
        reject(path, swapped.verify(&after), "测试程序路径越界")?;
    }
    let mut prior = restored.clone();
    let author = prior.get_mut(AUTHOR).ok_or("缺少作者测试")?;
    let meta = author.nextest.as_mut().ok_or("缺少 nextest 描述")?;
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
    programs::assemble(
        &after,
        &after.join("target/upstream/codex/codex-rs"),
        platform,
        Cache::None,
        &mut report,
        &pair,
        restored,
    )?;
    if report["compiler_runs"] != json!([]) || before.try_exists()? {
        return Err("作者测试搬迁后补编或访问了原目录".into());
    }
    execute(source, &after, platform, "move", &mut report)?;
    println!("M1-11 4.3 author relocation {}", report["compile_counts"]);
    Ok(())
}
