// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use cm_runtime::{author, config, host, runtime};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use toml::Value;

fn executable() -> PathBuf {
    env::var_os("CM_AUTHOR_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_cargo-cm")))
}

// 两个作者测试在不同的生成项目和用户目录中运行。只给调用方提供的私有副本写权限。
fn projects() -> Option<(PathBuf, &'static str)> {
    let case = match std::thread::current().name() {
        Some("template_without_nextest") => "cargo",
        Some("new_test_pack_update_and_rejections") => "nextest",
        _ => return None,
    };
    env::var_os("CM_AUTHOR_PROJECTS").map(|root| (PathBuf::from(root), case))
}

fn new_hello(root: &Path) -> PathBuf {
    cm(root, &["new", "hello"], true);
    let dir = root.join("hello");
    if let Some((base, case)) = projects() {
        assert!(base.is_absolute() && base.join(case).is_dir());
        for path in ["Cargo.toml", ".cargo/config.toml"] {
            assert_eq!(
                fs::read(dir.join(path)).unwrap(),
                fs::read(base.join("hello").join(path)).unwrap()
            );
        }
        assert!(!dir.join("Cargo.lock").exists());
        fs::copy(base.join("hello/Cargo.lock"), dir.join("Cargo.lock")).unwrap();
    }
    dir
}

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(executable());
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("NEXTEST") {
            cmd.env_remove(key);
        }
    }
    cmd.current_dir(dir)
        .env(
            "CM_SDK_PATH",
            env::current_dir().unwrap().join("../codex-modloader"),
        )
        .env("CARGO_NET_OFFLINE", "true")
        .env(
            "CARGO_TARGET_DIR",
            projects().map_or_else(|| dir.join("target"), |(root, case)| root.join(case)),
        )
        .env("CODEX_HOME", dir.join("codex-home"))
        .arg("cm");
    cmd
}

fn measured(action: &str, cmd: &mut Command) -> std::process::Output {
    let Some(traces) = env::var_os("CM_TEST_TRACES") else {
        return cmd.output().unwrap();
    };
    use std::io::Write;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};
    let case = match std::thread::current().name() {
        Some("template_without_nextest") => "cargo",
        Some("new_test_pack_update_and_rejections") => "nextest",
        _ => "portable",
    };
    let label = match action {
        "new" | "test" | "pack" | "check" => action,
        _ => "other",
    };
    let file = PathBuf::from(traces).join(format!("author-{case}-{}.csv", std::process::id()));
    if let Some(tool) = env::var_os("CM_TEST_METER") {
        cmd.env("CM_GENERATED_PROJECT_TRACE", &file)
            .env(
                "CM_GENERATED_CARGO",
                env::var_os("CARGO").unwrap_or_else(|| "cargo".into()),
            )
            .env("CARGO", &tool)
            .env("RUSTC_WRAPPER", &tool);
        if let Some(previous) = env::var_os("RUSTC_WRAPPER").filter(|s| !s.is_empty()) {
            cmd.env("CM_PREVIOUS_WRAPPER", previous);
        }
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros();
    let start = Instant::now();
    let out = cmd.output().unwrap();
    let line = format!(
        "{label},{stamp},{},{}\n",
        start.elapsed().as_micros(),
        u8::from(out.status.success())
    );
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .unwrap()
        .write_all(line.as_bytes())
        .unwrap();
    out
}

fn cm(dir: &Path, args: &[&str], ok: bool) -> String {
    let out = measured(args[0], command(dir).args(args));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.success(), ok, "{args:?}: {text}");
    text
}

fn archive(dir: &Path) -> PathBuf {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "cmod"))
        .unwrap()
}

fn manifest(file: &Path) -> Value {
    let mut zip = zip::ZipArchive::new(fs::File::open(file).unwrap()).unwrap();
    let mut read = |name: &str| {
        let mut data = Vec::new();
        zip.by_name(name).unwrap().read_to_end(&mut data).unwrap();
        data
    };
    assert!(
        std::str::from_utf8(&read("LICENSE"))
            .unwrap()
            .contains("MIT License")
    );
    assert!(
        std::str::from_utf8(&read("NOTICE"))
            .unwrap()
            .contains("codex-modloader")
    );
    let raw = read("mod.toml");
    author::check_manifest(&raw, false).unwrap();
    let m: Value = toml::from_str(std::str::from_utf8(&raw).unwrap()).unwrap();
    if let Some(binary) = m.get("binary") {
        let bytes = read(binary["path"].as_str().unwrap());
        assert_eq!(binary["size"].as_integer(), Some(bytes.len() as i64));
        assert_eq!(binary["sha256"].as_str().unwrap(), author::digest(&bytes));
    }
    m
}

#[test]
fn commands_and_portable_package() {
    if env::var_os("CM_HOST_FIXTURES_DIR").is_some() {
        let binary =
            PathBuf::from(env::var_os("CM_AUTHOR_BIN").expect("missing verified author CLI"));
        assert!(binary.is_absolute() && binary.is_file());
        assert_eq!(binary.file_stem().unwrap(), "cargo-cm");
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let help = cm(dir, &["--help"], true);
    for name in ["new", "test", "check", "pack"] {
        assert!(help.contains(name));
    }
    cm(dir, &["new", "../outside"], false);
    cm(dir, &["new", "hello"], true);
    cm(dir, &["new", "hello"], false);
    let template = fs::read_to_string(dir.join("hello/mod.toml")).unwrap();
    fs::write(
        dir.join("mod.toml"),
        format!("{template}\n[[resources]]\npath='theme.toml'\n"),
    )
    .unwrap();
    fs::write(dir.join("theme.toml"), "accent='green'").unwrap();
    cm(dir, &["pack"], true);
    let file = archive(dir);
    assert!(file.ends_with("hello-0.1.0-any.cmod"));
    assert!(manifest(&file).get("binary").is_none());
    cm(dir, &["check", "hello-0.1.0-any.cmod"], true);
    let before = fs::read(&file).unwrap();
    fs::write(
        dir.join("mod.toml"),
        format!("{template}\n[[resources]]\npath='../secret'\n"),
    )
    .unwrap();
    cm(dir, &["pack"], false);
    assert_eq!(fs::read(file).unwrap(), before);
    let theme = format!(
        r##"{template}
[[contributions]]
id="colors"
kind="theme"
resource="ui.theme"
capability="ui.theme"
[contributions.styles."diff.added"]
fg="#008866"
[[contributions]]
id="toggle"
kind="key_binding"
capability="ui.key"
resource="ctrl+g"
name="translate"
"##
    );
    fs::write(dir.join("mod.toml"), &theme).unwrap();
    cm(dir, &["pack"], true);
    let packed = manifest(&archive(dir));
    assert_eq!(
        packed["contributions"][0]["styles"]["diff.added"]["fg"].as_str(),
        Some("#008866")
    );
    assert_eq!(
        packed["compat"]["required_capabilities"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fs::write(dir.join("mod.toml"), theme.replace("ctrl+g", "ctrl+]")).unwrap();
    cm(dir, &["check"], false);
    fs::write(dir.join("mod.toml"), theme.replace("key_binding", "tool")).unwrap();
    cm(dir, &["pack"], false);
    let bad = template
        .replace("abi_major = 1", "abi_major = 2")
        .replace("^1.0", "^3.0")
        .replace("[compat]", "[compat]\nrequired_capabilities=['missing']");
    fs::write(dir.join("mod.toml"), bad).unwrap();
    let report = cm(dir, &["check"], false);
    for message in ["cm_api", "compat.abi", "unsupported capability"] {
        assert!(report.contains(message), "{report}");
    }
}

fn mock_tests(dir: &Path, nextest: Option<PathBuf>) {
    let path = env::var_os("PATH").unwrap();
    let binary = format!("cargo-nextest{}", env::consts::EXE_SUFFIX);
    let rustc = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(rustc.status.success());
    let bin = Path::new(std::str::from_utf8(&rustc.stdout).unwrap().trim()).join("bin");
    let paths = nextest
        .iter()
        .map(|p| p.parent().unwrap().to_owned())
        .chain([bin])
        .chain(env::split_paths(&path).filter(|dir| dir.is_dir() && !dir.join(&binary).exists()));
    let path = env::join_paths(paths).unwrap();
    let src = dir.join("src/lib.rs");
    let original = fs::read_to_string(&src).unwrap();
    let code=original.replace("let host = MockHost::new();",
        r#"let host = MockHost::new();
        std::fs::write("mock-ran", if std::env::var_os("NEXTEST_RUN_ID").is_some() { "nextest" } else { "cargo" }).unwrap();"#);
    for ok in [true, false] {
        let contents = if ok {
            code.clone()
        } else {
            code.replace("hello, cm", "unexpected")
        };
        fs::write(&src, contents).unwrap();
        let output = measured("test", command(dir).arg("test").env("PATH", &path));
        assert_eq!(output.status.success(), ok, "{output:?}");
        if !ok {
            let failure = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                failure.contains("unexpected") && failure.contains("hello, cm"),
                "{failure}"
            );
        }
        let marker = dir.join("mock-ran");
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            if nextest.is_some() {
                "nextest"
            } else {
                "cargo"
            }
        );
        fs::remove_file(marker).unwrap();
    }
    fs::write(src, original).unwrap();
}

#[test]
fn template_without_nextest() {
    let temp = tempfile::tempdir().unwrap();
    let dir = new_hello(temp.path());
    mock_tests(&dir, None);
    cm(&dir, &["pack"], true);
    assert!(archive(&dir).is_file());
}

#[test]
fn tool_errors_do_not_fall_back() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let runner = dir.join(format!("cargo-nextest{}", env::consts::EXE_SUFFIX));
    let cargo = dir.join(format!("cargo{}", env::consts::EXE_SUFFIX));
    let stub = dir.join("stub.rs");
    fs::write(
        &stub,
        r#"
fn main() {
    use std::{env,fs::OpenOptions,io::Write};
    let args=env::args().skip(1).collect::<Vec<_>>().join(" ");
    writeln!(OpenOptions::new().create(true).append(true).open("calls").unwrap(),"{args}").unwrap();
    eprintln!("preserved diagnostic");
    std::process::exit(env::var("CODE").unwrap().parse().unwrap());
}
"#,
    )
    .unwrap();
    assert!(
        Command::new("rustc")
            .arg(stub)
            .arg("-o")
            .arg(&cargo)
            .status()
            .unwrap()
            .success()
    );
    let run = |code: i32| {
        command(dir)
            .arg("test")
            .env("PATH", dir)
            .env("CARGO", &cargo)
            .env("CODE", code.to_string())
            .output()
            .unwrap()
    };
    let calls = dir.join("calls");
    let take = || {
        let actual = fs::read_to_string(&calls).unwrap();
        fs::remove_file(&calls).unwrap();
        actual
    };
    assert_eq!(run(33).status.code(), Some(33));
    assert_eq!(take().trim(), "test");
    fs::create_dir(&runner).unwrap();
    assert!(!run(0).status.success());
    assert!(!calls.exists());
    fs::remove_dir(&runner).unwrap();
    fs::copy(&cargo, &runner).unwrap();
    for code in [96, 100] {
        let output = run(code);
        assert_eq!(output.status.code(), Some(code));
        assert!(String::from_utf8_lossy(&output.stderr).contains("preserved diagnostic"));
        assert_eq!(take().trim(), "nextest run");
    }
}

#[test]
fn new_test_pack_update_and_rejections() {
    let temp = tempfile::tempdir().unwrap();
    let dir = new_hello(temp.path());
    mock_tests(&dir, env::var_os("CM_TEST_NEXTEST").map(PathBuf::from));
    let sentinel = dir.join("executed");
    let src = dir.join("src/lib.rs");
    let code = fs::read_to_string(&src).unwrap();
    let marker = format!("std::fs::write({sentinel:?}, b\"called\").unwrap();");
    let code = code.replace("Ok(format!", &format!("{marker}\n    Ok(format!"));
    fs::write(&src, &code).unwrap();
    fs::write(dir.join("postinstall.sh"), "exit 1").unwrap();
    let build = dir.join("build.rs");
    fs::write(&build, format!("fn main(){{{marker}}}")).unwrap();
    assert!(cm(&dir, &["pack"], false).contains("build scripts"));
    assert!(!sentinel.exists());
    fs::remove_file(build).unwrap();
    cm(&dir, &["pack"], true);
    let file = archive(&dir);
    let mut m = manifest(&file);
    let c = &m["contributions"][0];
    assert_eq!(c["description"].as_str(), Some("Say hello to someone."));
    assert_eq!(
        c["parameters"]["properties"]["name"]["type"].as_str(),
        Some("string")
    );
    let too_new = m["binary"].get("glibc_min").is_some_and(|v| {
        let (a, b) = v.as_str().unwrap().split_once('.').unwrap();
        (a.parse::<u32>().unwrap(), b.parse::<u32>().unwrap()) > (2, 28)
    });
    let report = cm(&dir, &["check"], !too_new);
    if too_new {
        assert!(report.contains("manylinux_2_28"), "{report}");
    }
    assert!(!sentinel.exists());
    let before = fs::read(&file).unwrap();
    let mut damaged = before.clone();
    damaged.truncate(damaged.len() / 2);
    fs::write(dir.join("broken.cmod"), damaged).unwrap();
    cm(&dir, &["check", "broken.cmod"], false);
    fs::remove_file(dir.join("broken.cmod")).unwrap();
    let home = cargo_cm::directory(temp.path()).unwrap().join("home");
    runtime::create_home(&home).unwrap();
    let package = home.join("mods").join(file.file_name().unwrap());
    fs::write(&package, &before).unwrap();
    call(&home, "hello, cm");
    assert!(sentinel.exists());
    fs::remove_file(&sentinel).unwrap();
    fs::write(src, code.replace("hello, {}", "hi, {}")).unwrap();
    cm(&dir, &["pack"], true);
    assert!(!sentinel.exists());
    assert_ne!(fs::read(&file).unwrap(), before);
    fs::copy(&file, &package).unwrap();
    call(&home, "hi, cm");
    let mut routes = m.clone();
    routes["contributions"] = toml::Value::try_from(serde_json::json!([
       {"kind":"cli_command","id":"alpha","resource":"alpha","capability":"cli.command.v1"},
       {"kind":"cli_command","id":"beta","resource":"beta","capability":"cli.command.v1"}
    ]))
    .unwrap();
    routes["compat"]["required_capabilities"] = toml::Value::try_from(["cli.command.v1"]).unwrap();
    let rows=["alpha","beta"].map(|id|serde_json::json!({"id":id,"name":id,"section":"cli","input":"none","help":"Test","route":7}));
    routes.as_table_mut().unwrap().insert(
        "commands".into(),
        Value::try_from(serde_json::json!({"version":1,"entries":rows})).unwrap(),
    );
    let check = |m: &Value| author::check_manifest(toml::to_string(m).unwrap().as_bytes(), false);
    assert!(check(&routes).unwrap_err().contains("duplicate"));
    routes["commands"]["entries"][1]["route"] = 8.into();
    check(&routes).unwrap();
    for (key, bad) in [
        ("dependencies", "[{ id='hello', version='^1' }]"),
        ("conflicts", "['hello']"),
    ] {
        let mut bad_manifest = m.clone();
        bad_manifest.as_table_mut().unwrap().insert(
            key.into(),
            format!("v={bad}").parse::<toml::Table>().unwrap()["v"].clone(),
        );
        assert!(check(&bad_manifest).is_err());
    }
    m["binary"]["target"] = "foreign".into();
    assert!(author::check_manifest(toml::to_string(&m).unwrap().as_bytes(), false).is_err());
}

fn call(home: &Path, result: &str) {
    let mut child = Command::new(env::current_exe().unwrap());
    for key in [
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "LD_AUDIT",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
    ] {
        child.env_remove(key);
    }
    assert!(
        child
            .args(["--exact", "invoke_native"])
            .env("CM_AUTHOR_TEST_HOME", home)
            .env("TEMP", home.parent().unwrap())
            .env("TMP", home.parent().unwrap())
            .env("CM_AUTHOR_EXPECT", result)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn invoke_native() {
    let Some(dir) = env::var_os("CM_AUTHOR_TEST_HOME") else {
        return;
    };
    let home = Path::new(&dir);
    host::bind_launch("0.1.0", "0.175.0", home).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let hub = runtime::Hub::load(home, &config::Options::default())
                .await
                .unwrap();
            let thread = hub.thread();
            let turn = thread.turn();
            let input = br#"{"phase":"call","tool":"greet","arguments":{"name":"cm"}}"#;
            let data = turn
                .dispatch("hello", "greet", input.to_vec(), Duration::from_secs(5))
                .unwrap()
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<String>(&data).unwrap(),
                env::var("CM_AUTHOR_EXPECT").unwrap()
            );
        });
}

#[test]
fn legacy_invoke_native_passes_without_home_or_expectation() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", "invoke_native"])
        .args(["--format=pretty", "--color=never"])
        .current_dir(dir)
        .envs([("TEMP", dir), ("TMP", dir), ("TMPDIR", dir)])
        .env_remove("CM_AUTHOR_TEST_HOME")
        .env_remove("CM_AUTHOR_EXPECT")
        .output()
        .unwrap();
    // 旧助手一旦到达原生结果断言，读取缺失的 CM_AUTHOR_EXPECT 就会失败。
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut lines = stdout.lines();
    for expected in ["running 1 test", "test invoke_native ... ok"] {
        assert!(lines.any(|line| line == expected), "{stdout}");
    }
    assert!(fs::read_dir(dir).unwrap().next().is_none());
}
