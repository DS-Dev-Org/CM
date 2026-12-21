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
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const TIMEOUT: Duration = Duration::from_secs(20);

struct Process(Child);

impl Process {
    fn finish(&mut self, timeout: Duration) -> ExitStatus {
        drop(self.0.stdin.take());
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "child {} timed out", self.0.id());
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn complete() {
    let current = thread::current();
    let name = current.name().unwrap();
    println!("\ncm-mod-host {name} {}", std::process::id());
}

fn completed(h: &managed::Harness, name: &str) -> bool {
    let child = h.child(name).stdout(Stdio::piped()).spawn().unwrap();
    let mut host = Process(child);
    let receipt = format!("cm-mod-host {name} {}", host.0.id());
    assert!(host.finish(Duration::from_secs(120)).success());
    let mut text = String::new();
    let output = host.0.stdout.take().unwrap();
    output.take(4096).read_to_string(&mut text).unwrap();
    text.lines().filter(|line| *line == receipt).count() == 1
}

#[test]
fn worker_requires_package() {
    let name = format!("cm-mod-host{}", env::consts::EXE_SUFFIX);
    if !env::current_exe().unwrap().ends_with(name) {
        let error = Package::read().expect_err("unlisted worker accepted");
        if env::var_os("CM_FIXTURE_HOME").is_some() {
            assert_eq!(error.to_string(), "missing worker");
            complete();
        }
        return;
    }
    // libtest 占用 stdout，子进程用另一条独占管道回传二进制帧。
    if protocol::serve(std::io::stdin().lock(), std::io::stderr().lock()).is_err() {
        std::process::exit(1);
    }
}

fn spawn(worker: &Path) -> Process {
    let mut command = Command::new(worker);
    command
        .current_dir(worker.parent().unwrap())
        .env_clear()
        .stdin(Stdio::piped());
    if cfg!(feature = "mod-host-prototype") {
        command.stdout(Stdio::piped()).stderr(Stdio::null());
    } else {
        command
            .args(["--exact", "worker_requires_package", "--nocapture"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
    }
    Process(command.spawn().unwrap())
}

#[cfg(feature = "mod-host-prototype")]
fn replies(child: &mut Process) -> &mut Option<std::process::ChildStdout> {
    &mut child.0.stdout
}

#[cfg(not(feature = "mod-host-prototype"))]
fn replies(child: &mut Process) -> &mut Option<std::process::ChildStderr> {
    &mut child.0.stderr
}

fn receive(child: &mut Process, expected: [u8; 16]) {
    let mut pipe = replies(child).take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        let mut reply = [0; 16];
        if pipe.read_exact(&mut reply).is_ok() {
            let _ = tx.send((reply, pipe));
        }
    });
    let (reply, pipe) = rx.recv_timeout(TIMEOUT).expect("missing worker response");
    reader.join().unwrap();
    *replies(child) = Some(pipe);
    assert_eq!(reply, expected);
}

fn start(plan: &PreparedPlan, safe: bool, id: [u8; 16]) -> Option<Process> {
    let plan = plan.plan();
    if safe || !plan.mods.values().any(|m| m.payload_sha256.is_some()) {
        return None;
    }
    let package = Package::read().unwrap();
    assert_eq!(package.target, plan.host.target);
    let mut child = spawn(&package.worker);
    let input = child.0.stdin.as_mut().unwrap();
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
        #[cfg(feature = "mod-host-prototype")]
        let program = Path::new(env!("CARGO_BIN_EXE_cm-mod-host"));
        #[cfg(not(feature = "mod-host-prototype"))]
        let program = h.exe.as_path();
        assert!(program.is_absolute());
        let worker = root.join(&path);
        fs::copy(program, &worker).unwrap();
        let sha = format!("{:x}", Sha256::digest(fs::read(&worker).unwrap()));
        if env::var_os("CM_TEST_NEXTEST").is_some() {
            let expected = env::var("CM_TEST_MOD_HOST_SHA256").ok();
            let actual = cfg!(feature = "mod-host-prototype").then_some(sha.as_str());
            assert_eq!(expected.as_deref(), actual);
        }
        assert!(!completed(&h, "no_such_worker_test"));
        assert!(completed(&h, "worker_requires_package"));
        let files = inventory["files"].as_array_mut().unwrap();
        if cfg!(feature = "mod-host-prototype") {
            assert_ne!(files[0]["sha256"], sha);
        }
        files.push(json!({"path":path,"mode":"100755","sha256":sha}));
        fs::write(file, serde_json::to_vec(&inventory).unwrap()).unwrap();
        assert!(completed(&h, "native_plans_have_separate_workers"));
        return;
    }

    let p = fixture::fixture("normal", false);
    let native = prepare(&p.home).unwrap();
    assert!(start(&native, true, [1; 16]).is_none());
    let mut one = start(&native, false, [1; 16]).unwrap();
    let second = fixture::fixture("normal", false);
    let other = prepare(&second.home).unwrap();
    let mut two = start(&other, false, [2; 16]).unwrap();
    assert_ne!(one.0.id(), two.0.id());
    one.0.stdin.as_mut().unwrap().write_all(&[2; 16]).unwrap();
    assert_eq!(one.finish(TIMEOUT).code(), Some(1));
    two.0.stdin.as_mut().unwrap().write_all(&[2; 16]).unwrap();
    receive(&mut two, [2; 16]);
    assert!(two.finish(TIMEOUT).success());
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
        child.0.stdin.take().unwrap().write_all(&bad).unwrap();
        assert_eq!(child.finish(TIMEOUT).code(), Some(1));
        let mut output = replies(&mut child).take().unwrap();
        assert_eq!(output.read(&mut [0]).unwrap(), 0);
    }
    complete();
}
