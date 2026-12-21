// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[allow(dead_code)]
mod fixture;
#[allow(dead_code)]
#[path = "fixture/managed.rs"]
mod managed;
#[path = "../src/bin/cm-mod-host/protocol.rs"]
mod protocol;

use cm_runtime::plan::{PreparedPlan, prepare};
use protocol::Package;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::{env, fs};

#[test]
fn worker_requires_package() {
    let name = format!("cm-mod-host{}", env::consts::EXE_SUFFIX);
    if !env::current_exe().unwrap().ends_with(name) {
        assert!(Package::read().is_err());
        return;
    }
    // libtest 占用 stdout，子进程用另一条独占管道回传二进制帧。
    if protocol::serve(std::io::stdin().lock(), std::io::stderr().lock()).is_err() {
        std::process::exit(1);
    }
}

fn spawn(worker: &Path) -> Child {
    Command::new(worker)
        .current_dir(worker.parent().unwrap())
        .env_clear()
        .args(["--exact", "worker_requires_package", "--nocapture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn receive(child: &mut Child, expected: [u8; 16]) {
    let mut reply = [0; 16];
    let output = child.stderr.as_mut().unwrap();
    output.read_exact(&mut reply).unwrap();
    assert_eq!(reply, expected);
}

fn start(plan: &PreparedPlan, safe: bool, id: [u8; 16]) -> Option<Child> {
    let plan = plan.plan();
    if safe || !plan.mods.values().any(|m| m.payload_sha256.is_some()) {
        return None;
    }
    let package = Package::read().unwrap();
    assert_eq!(package.target, plan.host.target);
    let mut child = spawn(&package.worker);
    let input = child.stdin.as_mut().unwrap();
    input.write_all(&package.greeting()).unwrap();
    input.write_all(&id).unwrap();
    receive(&mut child, id);
    Some(child)
}

fn install_theme(home: &Path) {
    let dir = home.with_file_name("theme");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("mod.toml"),
        r##"format_version=4
id="dawn"
kind="sdk"
version="1.0.0"
cm_api="^1.0"
[compat]
abi_major=1
abi_minor_min=0
abi_minor_max=0
host_api_min="0.0.0"
required_capabilities=["ui.theme"]
[provenance]
repository="https://example.org/test"
revision="0000000000000000000000000000000000000000"
license="MIT"
release_notes="theme"
[[contributions]]
kind="theme"
id="colors"
capability="ui.theme"
resource="ui.theme"
[contributions.styles."diff.added"]
fg="#123456"
"##,
    )
    .unwrap();
    let (name, data) = cm_runtime::pack_cmod(&dir).unwrap();
    fs::write(home.join("mods").join(name), data).unwrap();
}

#[test]
fn native_plans_have_separate_workers() {
    if env::var_os("CM_FIXTURE_HOME").is_none() {
        let h = managed::Harness::new();
        let root = h.exe.parent().unwrap().parent().unwrap();
        let file = root.join("cm-runtime-files.json");
        let mut inventory: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let path = format!("bin/cm-mod-host{}", env::consts::EXE_SUFFIX);
        fs::copy(&h.exe, root.join(&path)).unwrap();
        let mut unlisted = h.child("worker_requires_package");
        assert!(unlisted.status().unwrap().success());
        let files = inventory["files"].as_array_mut().unwrap();
        let sha = files[0]["sha256"].clone();
        files.push(json!({"path":path,"mode":"100755","sha256":sha}));
        fs::write(file, serde_json::to_vec(&inventory).unwrap()).unwrap();
        let mut host = h.child("native_plans_have_separate_workers");
        assert!(host.status().unwrap().success());
        return;
    }

    let p = fixture::fixture("normal", false);
    let native = prepare(&p.home).unwrap();
    assert!(start(&native, true, [1; 16]).is_none());
    let mut one = start(&native, false, [1; 16]).unwrap();
    let mut two = start(&native, false, [2; 16]).unwrap();
    assert_ne!(one.id(), two.id());
    one.stdin.as_mut().unwrap().write_all(&[2; 16]).unwrap();
    assert_eq!(one.wait().unwrap().code(), Some(1));
    two.stdin.as_mut().unwrap().write_all(&[2; 16]).unwrap();
    receive(&mut two, [2; 16]);
    drop(two.stdin.take());
    assert!(two.wait().unwrap().success());
    drop(native);

    fs::remove_file(&p.archive).unwrap();
    assert!(start(&prepare(&p.home).unwrap(), false, [3; 16]).is_none());
    install_theme(&p.home);
    let data = prepare(&p.home).unwrap();
    assert_eq!(data.plan().mods.len(), 1);
    assert!(start(&data, false, [3; 16]).is_none());

    let package = Package::read().unwrap();
    let hello = package.greeting();
    for position in [3, 4, hello.len() - 1] {
        let mut bad = hello.clone();
        bad[position] ^= 1;
        bad.extend([3; 16]);
        let mut child = spawn(&package.worker);
        child.stdin.take().unwrap().write_all(&bad).unwrap();
        let result = child.wait_with_output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stderr.is_empty());
    }
}
