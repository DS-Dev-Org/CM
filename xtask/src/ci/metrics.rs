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
        let duration = self.start.elapsed();
        let overhead = Instant::now();
        let usage = self
            .sampler
            .and_then(|child| child.wait_with_output().ok())
            .filter(|out| out.status.success())
            .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok())
            .unwrap_or_else(|| json!({"gaps":["sampler-unavailable"]}));
        let mut row = json!({"started_ms":self.stamp,"seconds":duration.as_secs_f64(),
                         "duration_us":duration.as_micros(),"resources":usage,
                         "collection_seconds":overhead.elapsed().as_secs_f64()});
        super::cpu::current().record(&mut row);
        row["bootstrap_jobs"] = json!(
            env::var("CARGO_BUILD_JOBS")
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
        );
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
        fs::write(path, metrics)?;
    }
    status
}

pub(super) fn report(root: &Path, entry: &str, platform: &str, input: &Path) -> Result<Vec<u8>> {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = super::capture(
        command(root, python)
            .args(["-I", "-B", "xtask/src/ci/performance.py", entry, platform])
            .arg(input),
    )?;
    Ok(output.stdout)
}

/// 工作区只观察测试程序的 rustc 请求。已有编译包装器仍负责实际执行。
pub(super) fn workspace(cmd: &mut std::process::Command) -> Result<tempfile::NamedTempFile> {
    let trace = tempfile::NamedTempFile::new()?;
    let wrapper = cmd
        .get_envs()
        .find(|(key, _)| *key == "RUSTC_WRAPPER")
        .map(|(_, value)| value.map(|v| v.to_owned()))
        .unwrap_or_else(|| env::var_os("RUSTC_WRAPPER"));
    if let Some(previous) = wrapper.filter(|s| !s.is_empty()) {
        cmd.env("CM_PREVIOUS_WRAPPER", previous);
    }
    cmd.env("RUSTC_WRAPPER", env::current_exe()?)
        .env("CM_WORKSPACE_TRACE", trace.path());
    Ok(trace)
}

pub(super) fn requests(file: &Path) -> Result<Value> {
    let mut counts = json!({"probe":0,"dependency":0,"compile":0,"link":0});
    for line in fs::read_to_string(file)?.lines() {
        let (action, _) = line.split_once(',').ok_or("缺少编译计量")?;
        let n = counts[action].as_u64().ok_or("未知编译计量")?;
        counts[action] = json!(n + 1);
    }
    Ok(counts)
}

/// 作者项目另计 Cargo 启动，两个入口均不落盘命令行。
pub(crate) fn measure_command() -> std::process::ExitCode {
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
    let link = compiler
        && args.iter().any(|a| {
            a.to_string_lossy()
                .strip_prefix("--emit=")
                .is_some_and(|values| values.split(',').any(|v| v == "link"))
        });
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
    let mut line = format!(
        "{action},{stamp},{elapsed},{}\n",
        u8::from(status.success())
    );
    if link {
        line.push_str(&format!(
            "link,{stamp},{elapsed},{}\n",
            u8::from(status.success())
        ));
    }
    let path = env::var_os("CM_GENERATED_PROJECT_TRACE")
        .or_else(|| env::var_os("CM_WORKSPACE_TRACE"))
        .expect("计量文件");
    if fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .is_err()
    {
        eprintln!("编译计量写入失败");
        return ExitCode::FAILURE;
    }
    ExitCode::from(
        status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1),
    )
}
