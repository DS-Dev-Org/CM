// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 启动、成功和复用分开计数。一个 Cargo 进程可以生成多个程序。
mod host_command;
mod host_link;
pub(super) use host_link::bind_host;

use super::{Result, save_report};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn begin(
    root: &Path,
    report: &mut Value,
    keys: &[String],
    cmd: &mut Command,
) -> Result<(std::process::Child, Instant, usize)> {
    let start = Instant::now();
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let mut child = cmd.spawn()?;
    let runs = &mut report["compiler_runs"];
    if runs.is_null() {
        *runs = json!([]);
    }
    let runs = runs.as_array_mut().expect("compile runs");
    let index = runs.len();
    let jobs = cmd
        .get_envs()
        .find(|(k, _)| *k == "CARGO_BUILD_JOBS")
        .and_then(|(_, v)| v?.to_str()?.parse::<usize>().ok());
    let driver = if cmd.get_program() == "mbx" {
        "mbx"
    } else {
        "cargo"
    };
    runs.push(
        json!({"id":index+1,"started_ms":timestamp,"units":keys,"status":"running",
        "driver":driver,"cargo_build_jobs":jobs}),
    );
    host_command::record(&mut runs[index], keys, cmd);
    for key in keys {
        let n = report["compile_counts"][key].as_u64().unwrap_or_default() + 1;
        report["compile_counts"][key] = json!(n);
        println!("CM compile unit={key} invocation={} count={n}", index + 1);
    }
    if let Err(err) = save_report(root, report) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err);
    }
    Ok((child, start, index))
}

pub(super) fn launch(
    root: &Path,
    report: &mut Value,
    keys: Vec<String>,
    cmd: &mut Command,
) -> Result<Output> {
    let trace = if !keys.iter().any(|k| k == "host")
        && std::env::var("CM_CI_METRICS").as_deref() != Ok("off")
    {
        Some(crate::ci::metrics::workspace(cmd)?)
    } else {
        None
    };
    let timing = super::timings::Capture::start(cmd);
    let (child, start, index) = begin(root, report, &keys, cmd)?;
    let audit = host_link::enabled(report, index);
    let observer = if cfg!(target_os = "linux") && timing.is_some() {
        let mut sampler = super::command(root, "python3");
        let script = if audit {
            sampler.stderr(Stdio::null());
            "xtask/src/ci/build/meter/host_link.py"
        } else {
            "xtask/src/ci/resources.py"
        };
        sampler
            .args(["-I", "-B", script])
            .arg(child.id().to_string())
            .args(["link", if trace.is_some() { "50" } else { "250" }])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .ok()
    } else {
        None
    };
    let output = child.wait_with_output()?;
    let run = &mut report["compiler_runs"][index];
    let duration = start.elapsed();
    run["seconds"] = json!(duration.as_secs_f64());
    run["duration_us"] = json!(duration.as_micros());
    if observer.is_some() || audit {
        let sample = observer
            .and_then(|child| child.wait_with_output().ok())
            .filter(|v| v.status.success())
            .and_then(|v| serde_json::from_slice(&v.stdout).ok())
            .unwrap_or(Value::Null);
        if audit {
            host_link::record(run, &sample);
        } else {
            run["link_observation"] = sample;
        }
    }
    if let Some(trace) = trace {
        run["requests"] = crate::ci::metrics::requests(trace.path())?;
    }
    if let Some(chart) = timing {
        run["timing"] = chart
            .finish(root, index, &run["requests"])
            .unwrap_or_else(|_| json!({"status":"unavailable"}));
    }
    run["exit"] = json!(output.status.code());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        run["signal"] = json!(output.status.signal());
    }
    run["status"] = json!(if output.status.success() {
        "passed"
    } else {
        "failed"
    });
    save_report(root, report)?;
    if !output.status.success() {
        return Err(format!("编译 {keys:?} 失败 {}", output.status).into());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_compilation_is_not_a_hit_or_a_pass() {
        let root = tempfile::tempdir().unwrap();
        let mut report = json!({});
        let mut cmd = Command::new("rustc");
        cmd.current_dir(root.path())
            .arg("-")
            .stdin(std::process::Stdio::piped());
        let (mut child, ..) = begin(root.path(), &mut report, &["host".into()], &mut cmd).unwrap();
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        let saved: Value =
            serde_json::from_slice(&std::fs::read(root.path().join(super::super::REPORT)).unwrap())
                .unwrap();
        assert_eq!(saved["compile_counts"]["host"], 1);
        assert_eq!(saved["compiler_runs"][0]["status"], "running");
        assert!(saved["programs"]["host"].is_null());
    }

    #[test]
    fn starts_survive_failure_and_missing_executable_is_not_counted() {
        let root = tempfile::tempdir().unwrap();
        let mut report = json!({});
        let launch_host = |report: &mut Value, cmd: &mut Command| {
            launch(root.path(), report, vec!["host".into()], cmd)
        };
        assert!(launch_host(&mut report, &mut Command::new(root.path().join("absent"))).is_err());
        assert!(report.get("compile_counts").is_none());
        assert!(report.get("compiler_runs").is_none());
        assert!(launch_host(&mut report, Command::new("rustc").arg("--cm-test-invalid")).is_err());
        let recorded: Value =
            serde_json::from_slice(&std::fs::read(root.path().join(super::super::REPORT)).unwrap())
                .unwrap();
        assert_eq!(recorded["compile_counts"]["host"], 1);
        assert_eq!(recorded["compiler_runs"][0]["status"], "failed");
        assert_eq!(
            recorded["compiler_runs"][0]["host_command"],
            json!({"status": "unrecognized"})
        );
    }
}
