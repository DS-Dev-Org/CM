// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 快速通道和构建库共用同一套清单对照、退出码和 JUnit 校验。
use std::env;
use std::fs;
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};

use super::{Platform, Result, build, command, tools};

fn summary(line: &str) -> Result {
    println!("{line}");
    if let Some(file) = env::var_os("GITHUB_STEP_SUMMARY") {
        writeln!(
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)?,
            "\n{line}\n"
        )?;
    }
    Ok(())
}

fn scope(
    root: &Path,
    platform: &Platform,
    name: &str,
    args: &[&str],
    helper: Option<&Path>,
    record: &mut Value,
) -> Result {
    let mut dest = root.join("target/rust-tests").join(platform.name);
    if name == "mod-host" {
        // 快检计量只接受一级目录内的冻结范围。
        dest.push("prototypes");
    }
    dest.push(name);
    fs::create_dir_all(&dest)?;
    let result = dest.join("result.json");
    if result.try_exists()? {
        fs::remove_file(&result)?;
    }
    let scratch = build::windows_temp(platform)?;
    let cwd = if name == "examples" {
        root.join("examples/mods")
    } else {
        root.to_owned()
    };
    let runner = tools::runner(root, platform)?;
    let mut cmd = command(&cwd, if cfg!(windows) { "python" } else { "python3" });
    cmd.args(["-I", "-B"])
        .arg(root.join("xtask/src/ci/nextest.py"))
        .arg(runner.get_program())
        .args([name, platform.name])
        .arg(&dest)
        .args(args)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("CM_TEST_MODS_TARGET_DIR", root.join("target/cm-test-mods"))
        .env("CM_TEST_NEXTEST", runner.get_program())
        .env("CM_TEST_METER", env::current_exe()?)
        .env_remove("CM_AUTHOR_BIN")
        .env_remove("CM_HOST_FIXTURES_DIR")
        .env_remove("NEXTEST_RETRIES")
        .env_remove("NEXTEST_FAIL_FAST")
        .env_remove("RUST_TEST_THREADS");
    cmd.env_remove("CM_AUTHOR_COMPILE_SLOTS");
    if let Some(n) = super::cpu::current().count()
        && env::var("CM_CI_AUTHOR_JOBS").as_deref() != Ok("serial")
    {
        cmd.env("CM_AUTHOR_COMPILE_SLOTS", n.to_string());
    }
    if name.starts_with("worker") {
        cmd.env("CM_HOST_FIXTURES_DIR", root.join("target/host-fixtures"));
        if let Some(path) = helper {
            cmd.env("CM_AUTHOR_BIN", path);
        }
    }
    if let Some(temp) = &scratch {
        cmd.envs([("TEMP", temp.path()), ("TMP", temp.path())]);
    }
    // 临时作者项目在仓库外。显式带入锁定版本，避免 rustup 在该目录选中用户默认工具链。
    // Rosetta 在下面继续覆盖为对应的 x64 工具链。
    cmd.env("RUSTUP_TOOLCHAIN", build::upstream_toolchain(root)?);
    tools::test_environment(root, platform, &mut cmd)?;
    let status = cmd.status()?;
    *record = serde_json::from_slice(&fs::read(result)?)?;
    let junit = dest.join("junit.xml");
    if junit.is_file() {
        record["junit"] = json!(fs::read_to_string(junit)?);
    }
    if let Some(scratch) = scratch {
        scratch.close()?;
    }
    if !status.success() || record["exit"] != 0 || record["junit"].is_null() {
        return Err(format!("{name} 测试或报告失败 {status}").into());
    }
    Ok(())
}

pub(super) fn worker(
    root: &Path,
    platform: &Platform,
    args: &[&str],
    helper: Option<&Path>,
    report: &mut Value,
) -> Result {
    let restored = report["programs"]
        .as_object()
        .ok_or("程序清单缺失")?
        .values()
        .filter(|r| r["action"] == "restored")
        .count();
    summary(&format!(
        "程序复用 {restored} 项，来源见 cache-report.json 的 programs。文档测试在快速通道独立执行。Host 冒烟见 smoke 阶段。"
    ))?;
    let mut record = json!({});
    let result = scope(root, platform, "worker", args, helper, &mut record);
    let valid = report["nextest_inputs"]["targets"] == record["targets"];
    report["rust_tests"] = json!([record]);
    result?;
    if !valid {
        return Err("列出的目标与编译清单不符".into());
    }
    Ok(())
}

pub(super) fn mod_host(root: &Path, platform: &Platform) -> Result {
    let args = [
        "--locked",
        "-p",
        "cm-runtime",
        "--test",
        "mod_host",
        "--features",
        "cm-runtime/mod-host-prototype",
    ];
    let mut record = json!({});
    scope(root, platform, "mod-host", &args, None, &mut record)?;
    let sha = record["inputs"]["binaries"]["aux-cm-mod-host"]
        .as_str()
        .ok_or("缺少 cm-mod-host 程序摘要")?;
    summary(&format!(
        "cm-mod-host · {} · SHA-256 `{sha}`",
        platform.name
    ))
}

pub(super) fn quick(root: &Path, platform: &Platform, examples_only: bool) -> Result {
    tools::prepare_nextest(root, platform)?;
    let mut scopes: Vec<(&str, &[&str], bool)> = vec![];
    if !examples_only {
        let python = if cfg!(windows) { "python" } else { "python3" };
        let probe = command(root, python)
            .args(["-I", "-B", "xtask/src/ci/test_nextest.py"])
            .arg(tools::nextest(root))
            .output()?;
        if !probe.status.success() {
            return Err(format!(
                "报告对照用例失败 {}{}",
                String::from_utf8_lossy(&probe.stdout),
                String::from_utf8_lossy(&probe.stderr)
            )
            .into());
        }
        println!("报告对照通过，已验证零重试、四类失败终态及失败的文档测试");
        match platform.name {
            "linux-x64" => scopes.push((
                "workspace",
                &["--workspace", "--features", "codex-modloader/testing"],
                true,
            )),
            "windows-x64" => scopes.extend([
                (
                    "abi",
                    &["-p", "codex-modloader-abi", "--test", "c_layout"][..],
                    false,
                ),
                (
                    "sdk",
                    &[
                        "-p",
                        "codex-modloader",
                        "-p",
                        "cargo-cm",
                        "--features",
                        "codex-modloader/testing",
                    ][..],
                    true,
                ),
                (
                    "runtime",
                    &["-p", "cm-runtime", "--features", "fault-injection"][..],
                    true,
                ),
            ]),
            _ => return Err("快速通道只支持 Linux 与 Windows x64".into()),
        }
    }
    scopes.push(("examples", &["--workspace"], false));
    let mut failures = Vec::new();
    let mut commands = json!({});
    let mut pack_helper = None;
    for (name, selection, docs) in scopes {
        let mut args = vec!["--locked"];
        args.extend_from_slice(selection);
        let mut outcome = json!({});
        if let Err(e) = scope(root, platform, name, &args, None, &mut outcome) {
            eprintln!("{name} {e}");
            failures.push(name.to_owned());
        } else if matches!(name, "workspace" | "sdk") {
            pack_helper = outcome["pack_helper"].as_str().map(str::to_owned);
        }
        commands[name] = json!({"exit":outcome["exit"],"args":args,
            "metadata_exit":outcome["metadata_exit"],"list_exit":outcome["list_exit"],
            "listed_binaries":outcome["listed_binaries"]});
        if docs {
            let status = command(root, "cargo")
                .args(["test", "--doc"])
                .args(&args)
                .env("CARGO_TARGET_DIR", root.join("target"))
                .status()?;
            commands[name]["doc_exit"] = json!(status.code());
            summary(&format!("文档测试 {name} · {status}"))?;
            if !status.success() {
                failures.push(format!("{name} --doc"));
            }
        }
    }
    if let Err(e) = build::pack_examples(root, pack_helper.as_deref(), &mut commands["examples"]) {
        failures.push(format!("examples pack {e}"));
    }
    let dest = root.join("target/rust-tests").join(platform.name);
    fs::write(
        dest.join("commands.json"),
        serde_json::to_vec_pretty(&commands)?,
    )?;
    if !failures.is_empty() {
        return Err(format!("快速检查失败 {failures:?}").into());
    }
    Ok(())
}
