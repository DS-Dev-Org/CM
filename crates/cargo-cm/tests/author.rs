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

fn cm(dir: &Path, args: &[&str], ok: bool) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_cargo-cm"))
        .current_dir(dir)
        .env(
            "CM_SDK_PATH",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../codex-modloader"),
        )
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .arg("cm")
        .args(args)
        .output()
        .unwrap();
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

#[test]
fn new_test_pack_update_and_rejections() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("hello");
    cm(temp.path(), &["new", "hello"], true);
    assert!(cm(&dir, &["test"], true).contains("greets ... ok"));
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
