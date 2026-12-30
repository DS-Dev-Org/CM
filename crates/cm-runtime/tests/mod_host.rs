// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[cfg(feature = "mod-host-prototype")]
#[path = "fixture/extensions.rs"]
#[allow(dead_code)]
mod extensions;
#[allow(dead_code)]
mod fixture;
#[allow(dead_code)]
#[path = "fixture/managed.rs"]
mod managed;
#[cfg(feature = "mod-host-prototype")]
#[path = "mod_host/native.rs"]
mod native;
#[path = "../src/bin/cm-mod-host/protocol.rs"]
mod protocol;
#[cfg(feature = "mod-host-prototype")]
#[path = "../src/bin/cm-mod-host/wire.rs"]
mod wire;

use cm_runtime::plan::{PreparedPlan, prepare};
use proptest::prelude::Rng;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestRunner};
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

    fn terminate(&mut self) -> std::io::Result<ExitStatus> {
        if let Ok(Some(status)) = self.0.try_wait() {
            return Ok(status);
        }
        let _ = self.0.kill();
        self.0.wait()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

fn complete() {
    let current = thread::current();
    let name = current.name().unwrap();
    println!("\ncm-mod-host {name} {}", std::process::id());
}

fn completed(h: &managed::Harness, name: &str, inventory: &[u8]) -> bool {
    let pin = format!("{:x}", Sha256::digest(inventory));
    let child = h
        .child(name)
        .env("CM_FIXTURE_INVENTORY_SHA256", pin)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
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
        let error = Package::read(None).expect_err("unlisted worker accepted");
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
    #[cfg(not(target_env = "musl"))]
    let mut command = Command::new(worker);
    #[cfg(target_env = "musl")]
    let mut command = {
        let mut command = Command::new(worker.with_file_name(cm_runtime::package::MUSL_LOADER));
        command
            .arg("--library-path")
            .arg(worker.parent().unwrap())
            .arg(worker);
        command
    };
    command
        .current_dir(worker.parent().unwrap())
        .env_clear()
        .stdin(Stdio::piped());
    if cfg!(feature = "mod-host-prototype") {
        command.stdout(Stdio::piped());
        if worker.with_file_name("ready-test").is_dir() {
            command.stderr(Stdio::piped());
        } else if env::var_os("CM_TEST_ORPHAN").is_none() {
            command.stderr(Stdio::null());
        }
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
    let response = rx.recv_timeout(TIMEOUT);
    if response.is_err() {
        let _ = child.terminate();
    }
    reader.join().unwrap();
    let (reply, pipe) = response.expect("missing worker response");
    *replies(child) = Some(pipe);
    assert!(reply == expected, "foreign worker response");
}

fn launch(plan: &cm_runtime::plan::RuntimePlan, safe: bool) -> Option<(Process, Package)> {
    if safe || !plan.mods.values().any(|m| m.payload_sha256.is_some()) {
        return None;
    }
    let pin = env::var("CM_FIXTURE_INVENTORY_SHA256").unwrap();
    let package = Package::read(Some((&plan.host, &pin))).unwrap();
    Some((spawn(&package.worker), package))
}

fn start(plan: &PreparedPlan, safe: bool) -> Option<(Process, [u8; 16])> {
    let (mut child, package) = launch(plan.plan(), safe)?;
    let id = session();
    let input = child.0.stdin.as_mut().unwrap();
    input.write_all(&package.greeting()).unwrap();
    input.write_all(&id).unwrap();
    receive(&mut child, id);
    Some((child, id))
}

fn session() -> [u8; 16] {
    // 测试父进程使用独立的系统随机种子，不继承属性测试的固定种子。
    let mut runner = TestRunner::new(Config {
        rng_seed: RngSeed::Random,
        rng_algorithm: RngAlgorithm::ChaCha,
        ..Config::default()
    });
    let id: [u8; 16] = runner.rng().random();
    assert!(id != [0; 16]);
    id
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

fn packaged_test(test: &str) {
    let h = managed::Harness::new();
    let root = h.exe.parent().unwrap().parent().unwrap();
    let file = root.join("cm-runtime-files.json");
    let original = fs::read(&file).unwrap();
    let mut inventory: Value = serde_json::from_slice(&original).unwrap();
    let path = format!("bin/cm-mod-host{}", env::consts::EXE_SUFFIX);
    #[cfg(all(feature = "mod-host-prototype", not(target_env = "musl")))]
    let program = Path::new(env!("CARGO_BIN_EXE_cm-mod-host"));
    #[cfg(all(feature = "mod-host-prototype", target_env = "musl"))]
    let program = Path::new(&env::var_os("CM_TEST_MUSL_BUNDLE").unwrap()).join("cm-mod-host");
    #[cfg(all(feature = "mod-host-prototype", target_env = "musl"))]
    let program = program.as_path();
    #[cfg(not(feature = "mod-host-prototype"))]
    let program = h.exe.as_path();
    assert!(program.is_absolute());
    let worker = root.join(&path);
    fs::copy(program, &worker).unwrap();
    let image = fs::read(&worker).unwrap();
    let sha = format!("{:x}", Sha256::digest(&image));
    if env::var_os("CM_TEST_NEXTEST").is_some() {
        let expected = env::var("CM_TEST_MOD_HOST_SHA256").ok();
        let actual = cfg!(feature = "mod-host-prototype").then_some(sha.as_str());
        assert_eq!(expected.as_deref(), actual);
    }
    let other = if cfg!(target_arch = "aarch64") {
        "x86_64"
    } else {
        "aarch64"
    };
    let err = protocol::check_image(&image, other).unwrap_err();
    assert_eq!(err.to_string(), "worker architecture mismatch");
    drop(image);
    assert!(!completed(&h, "no_such_worker_test", &original));
    assert!(completed(&h, "worker_requires_package", &original));
    let files = inventory["files"].as_array_mut().unwrap();
    if cfg!(feature = "mod-host-prototype") {
        assert_ne!(files[0]["sha256"], sha);
    }
    files.push(json!({"path":path,"mode":"100755","sha256":sha}));
    #[cfg(target_env = "musl")]
    for name in [cm_runtime::package::MUSL_LOADER, "libgcc_s.so.1"] {
        let file = root.join("bin").join(name);
        fs::copy(program.with_file_name(name), &file).unwrap();
        let sha = format!("{:x}", Sha256::digest(fs::read(&file).unwrap()));
        files.push(json!({"path":format!("bin/{name}"),"mode":"100755","sha256":sha}));
    }
    let pinned = serde_json::to_vec(&inventory).unwrap();
    fs::write(file, &pinned).unwrap();
    assert!(completed(&h, test, &pinned));
}

fn separate_sessions(native: &PreparedPlan) {
    let (mut one, first) = start(native, false).unwrap();
    let second = fixture::fixture("normal", false);
    let other = prepare(&second.home).unwrap();
    let (mut two, id) = start(&other, false).unwrap();
    assert_ne!(one.0.id(), two.0.id());
    assert!(first != id, "workers shared a session");
    one.0.stdin.as_mut().unwrap().write_all(&id).unwrap();
    assert_eq!(one.finish(TIMEOUT).code(), Some(1));
    assert_eof(&mut one);

    // 已完成握手的实例在探测帧中途遇到 EOF，必须自行拒绝且不返回数据。
    let (mut truncated, frame) = start(native, false).unwrap();
    assert!(frame != first && frame != id);
    let mut pipe = truncated.0.stdin.take().unwrap();
    pipe.write_all(&frame[..8]).unwrap();
    drop(pipe);
    assert_eq!(truncated.finish(TIMEOUT).code(), Some(1));
    assert_eof(&mut truncated);

    // 另起一个实例，保留写端。故障注入需要分别核对终止请求和退出状态。
    let (mut lost, replacement) = start(native, false).unwrap();
    assert!(replacement != first && replacement != id && replacement != frame);
    let input = lost.0.stdin.as_mut().unwrap();
    input.write_all(&replacement[..8]).unwrap();
    assert!(lost.0.try_wait().unwrap().is_none());
    lost.0.kill().expect("worker termination request failed");
    let status = lost.0.wait().expect("failed to reap worker");
    assert!(!status.success());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }
    assert_eof(&mut lost);
    two.0.stdin.as_mut().unwrap().write_all(&id).unwrap();
    receive(&mut two, id);
    assert!(two.finish(TIMEOUT).success());
    assert_eof(&mut two);
}

fn assert_eof(child: &mut Process) {
    let mut output = replies(child).take().unwrap();
    assert_eq!(output.read(&mut [0]).unwrap(), 0);
}

fn rejected_handshakes(package: &Package) {
    let reject = |frame: &[u8]| {
        let mut child = spawn(&package.worker);
        child.0.stdin.take().unwrap().write_all(frame).unwrap();
        assert_eq!(child.finish(TIMEOUT).code(), Some(1));
        assert_eof(&mut child);
    };
    let mut hello = package.greeting();
    for position in [3, 4, hello.len() - 1] {
        let mut bad = hello.clone();
        bad[position] ^= 1;
        bad.extend([3; 16]);
        reject(&bad);
    }
    hello.extend([0; 16]);
    reject(&hello);
    // 截断样本保留非零前缀，避免仅凭空标识检查就误通过。
    hello.truncate(hello.len() - 16);
    hello.extend([3; 15]);
    reject(&hello);
}

#[test]
fn native_plans_have_separate_workers() {
    if env::var_os("CM_FIXTURE_HOME").is_none() {
        packaged_test("native_plans_have_separate_workers");
        return;
    }

    let p = fixture::fixture("normal", false);
    let native = prepare(&p.home).unwrap();
    let pin = env::var("CM_FIXTURE_INVENTORY_SHA256").unwrap();
    let host = &native.plan().host;
    let mut foreign = host.clone();
    foreign.executable_sha256 = "0".repeat(64);
    let err = Package::read(Some((&foreign, &pin))).unwrap_err();
    assert_eq!(err.to_string(), "unexpected host");
    let err = Package::read(Some((host, &"0".repeat(64)))).unwrap_err();
    assert_eq!(err.to_string(), "unexpected package");
    assert!(start(&native, true).is_none());
    separate_sessions(&native);
    drop(native);

    let selection = p.home.join("cm-runtime.toml");
    fs::write(&selection, "format_version = 2\nenabled = []\n").unwrap();
    let disabled = prepare(&p.home).unwrap();
    assert!(disabled.plan().candidate_manifests.contains_key("example"));
    assert!(disabled.plan().mods.is_empty());
    assert!(start(&disabled, false).is_none());
    drop(disabled);
    fs::remove_file(selection).unwrap();
    fs::remove_file(&p.archive).unwrap();
    assert!(start(&prepare(&p.home).unwrap(), false).is_none());
    install_theme(&p.home);
    let data = prepare(&p.home).unwrap();
    assert_eq!(data.plan().mods.len(), 1);
    assert!(start(&data, false).is_none());

    rejected_handshakes(&Package::read(Some((&data.plan().host, &pin))).unwrap());
    complete();
}
