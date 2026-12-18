// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 观察进程树，不把命令行、用户路径或环境写入报告。
use super::{Result, command};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::Path,
    process::{Child, Stdio},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(super) fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub(super) struct Measure {
    start: Instant,
    stamp: u128,
    sampler: Option<Child>,
}

impl Measure {
    pub(super) fn begin(root: &Path) -> Self {
        let stamp = now();
        let start = Instant::now();
        let python = if cfg!(windows) { "python" } else { "python3" };
        let sampler = if env::var("CM_CI_METRICS").as_deref() == Ok("off") {
            None
        } else {
            command(root, python)
                .args(["-I", "-B", "xtask/src/ci/resources.py"])
                .arg(std::process::id().to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .ok()
        };
        Self {
            start,
            stamp,
            sampler,
        }
    }

    pub(super) fn finish(self, name: &str) -> Value {
        let seconds = self.start.elapsed().as_secs_f64();
        let overhead = Instant::now();
        let usage = self
            .sampler
            .and_then(|child| child.wait_with_output().ok())
            .filter(|out| out.status.success())
            .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok())
            .unwrap_or_else(|| json!({"gaps":["sampler-unavailable"]}));
        let cpu = std::thread::available_parallelism().map(|n| n.get()).ok();
        let row = json!({"started_ms":self.stamp,"seconds":seconds,"resources":usage,
                         "collection_seconds":overhead.elapsed().as_secs_f64(),"logical_cpu":cpu,
                         "cpu_source":"std::thread::available_parallelism"});
        println!("CM resource {name} {row}");
        row
    }
}

pub(super) fn quick(
    root: &Path,
    platform: &str,
    name: &str,
    task: impl FnOnce() -> Result,
) -> Result {
    let measure = Measure::begin(root);
    let status = task();
    let mut row = measure.finish(name);
    row["success"] = json!(status.is_ok());
    let dir = root.join("target/rust-tests").join(platform);
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join(format!("resource-{name}.json")),
        serde_json::to_vec(&row)?,
    )?;
    if name == "rust-tests" {
        let path = dir.join("performance.json");
        let metrics = report(root, "quick", platform, &path)?;
        fs::write(path, serde_json::to_vec(&metrics)?)?;
    }
    status
}

pub(super) fn report(root: &Path, entry: &str, platform: &str, input: &Path) -> Result<Value> {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = super::capture(
        command(root, python)
            .args(["-I", "-B", "xtask/src/ci/performance.py", entry, platform])
            .arg(input),
    )?;
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// 只在作者集成用例的临时项目中充当 Cargo 和 rustc 的观察入口。
pub(crate) fn measure_generated() -> std::process::ExitCode {
    use std::io::Write;
    use std::process::{Command, ExitCode};
    let mut args = env::args_os().skip(1).peekable();
    let compiler = args
        .peek()
        .and_then(|p| Path::new(p).file_stem())
        .is_some_and(|s| s == "rustc");
    let mut cmd = if compiler {
        if let Some(wrapper) = env::var_os("CM_PREVIOUS_WRAPPER") {
            Command::new(wrapper)
        } else {
            Command::new(args.next().expect("rustc"))
        }
    } else {
        let cargo = env::var_os("CM_GENERATED_CARGO").expect("作者测试的 Cargo");
        let mut cmd = Command::new(&cargo);
        cmd.env("CARGO", cargo);
        cmd
    };
    let args = args.collect::<Vec<_>>();
    let emits = args
        .iter()
        .any(|s| s.to_string_lossy().starts_with("--emit"));
    let primary = env::var_os("CARGO_PRIMARY_PACKAGE").is_some();
    let action = match (compiler, emits, primary) {
        (false, _, _) => "cargo",
        (true, false, _) => "probe",
        (true, true, true) => "compile",
        (true, true, false) => "dependency",
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    let start = Instant::now();
    let status = match cmd.args(args).status() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("启动生成项目工具失败 {error}");
            return ExitCode::FAILURE;
        }
    };
    let elapsed = start.elapsed().as_micros();
    let line = format!(
        "{action},{stamp},{elapsed},{}\n",
        u8::from(status.success())
    );
    let path = env::var_os("CM_GENERATED_PROJECT_TRACE").expect("作者计量文件");
    if fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .is_err()
    {
        eprintln!("生成项目计量写入失败");
        return ExitCode::FAILURE;
    }
    ExitCode::from(
        status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1),
    )
}
