// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::error::Error;
use std::path::Path;
use std::process::{Command, Output};

mod build;
mod workers;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

struct Platform {
    name: &'static str,
    runner: &'static str,
    host: &'static str,
    reference: &'static str,
    image: Option<&'static str>,
}

const PLATFORMS: &[Platform] = &[
    Platform {
        name: "linux-x64",
        runner: "ubuntu-24.04",
        host: "x86_64-unknown-linux-gnu",
        reference: "x86_64-unknown-linux-musl",
        image: Some("quay.io/pypa/manylinux_2_28_x86_64:latest"),
    },
    Platform {
        name: "linux-arm64",
        runner: "ubuntu-24.04-arm",
        host: "aarch64-unknown-linux-gnu",
        reference: "aarch64-unknown-linux-musl",
        image: Some("quay.io/pypa/manylinux_2_28_aarch64:latest"),
    },
    Platform {
        name: "windows-x64",
        runner: "windows-2025",
        host: "x86_64-pc-windows-msvc",
        reference: "x86_64-pc-windows-msvc",
        image: None,
    },
    Platform {
        name: "windows-arm64",
        runner: "windows-11-arm",
        host: "aarch64-pc-windows-msvc",
        reference: "aarch64-pc-windows-msvc",
        image: None,
    },
    Platform {
        name: "macos-arm64",
        runner: "macos-26",
        host: "aarch64-apple-darwin",
        reference: "aarch64-apple-darwin",
        image: None,
    },
    Platform {
        name: "macos-x64",
        runner: "macos-26",
        host: "aarch64-apple-darwin",
        reference: "x86_64-apple-darwin",
        image: None,
    },
];

impl Platform {
    fn find(name: &str) -> Result<&'static Self> {
        PLATFORMS
            .iter()
            .find(|platform| platform.name == name)
            .ok_or_else(|| format!("未知 CI 平台 {name}").into())
    }

    fn target(&self) -> Option<&str> {
        (self.reference.ends_with("-apple-darwin") && self.host != self.reference)
            .then_some(self.reference)
    }
}

fn command(root: &Path, program: &str) -> Command {
    let mut command = Command::new(program);
    command.current_dir(root);
    command
}

fn run_command(command: &mut Command) -> Result {
    let status = command
        .status()
        .map_err(|error| format!("{command:?}：{error}"))?;
    if !status.success() {
        return Err(format!("{command:?} 退出状态 {status}").into());
    }
    Ok(())
}

fn capture(command: &mut Command) -> Result<Output> {
    let result = command.output()?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr)
            .trim()
            .to_owned()
            .into());
    }
    Ok(result)
}

pub(crate) fn run(root: &Path, args: &[String]) -> Result {
    match args {
        [action] if action == "fuzz" => fuzz(root),
        [action, base] if action == "host-required" => {
            let changed = capture(command(root, "git").args([
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                base,
                "HEAD",
                "--",
            ]))?;
            println!("{}", host_required(&changed.stdout));
            Ok(())
        }
        [action, platform] if action == "prepare" => {
            build::prepare(root, Platform::find(platform)?)
        }
        [action, repository, platform, kind] if action == "render-shell" => {
            let yaml = workers::render(repository, Platform::find(platform)?, kind.parse()?)?;
            print!("{yaml}");
            Ok(())
        }
        [action, repository] if action == "check-shells" => workers::check_shells(root, repository),
        [action, kind] if action == "dispatch" => workers::dispatch(root, kind.parse()?),
        [action, kind] if action == "worker-names" => workers::worker_names(kind.parse()?),
        [action] if action == "wait" => workers::wait(root),
        [action] if action == "report" => workers::report(root),
        [platform] => build::run(root, Platform::find(platform)?),
        _ => Err(concat!(
            "用法 cargo xtask ci <平台>、ci prepare <平台>、ci fuzz、",
            "ci host-required <base>、ci render-shell <组织/CM> <平台> <standard|mbx>、",
            "ci check-shells <组织/CM> 或 ci dispatch <standard|mbx>",
        )
        .into()),
    }
}

fn host_required(paths: &[u8]) -> bool {
    paths.split(|byte| *byte == 0).any(|path| {
        path == b"upstream.toml"
            || [
                b"integration/".as_slice(),
                b"crates/cm-codex/",
                b"crates/cm-runtime/src/ui/",
            ]
            .iter()
            .any(|prefix| path.starts_with(prefix))
    })
}

fn fuzz(root: &Path) -> Result {
    if !root.join("fuzz/Cargo.toml").is_file() {
        println!("仓库暂无 fuzz 目标");
        return Ok(());
    }
    run_command(command(root, "rustup").args([
        "toolchain",
        "install",
        "nightly",
        "--profile",
        "minimal",
    ]))?;
    run_command(command(root, "cargo").args(["+nightly", "install", "cargo-fuzz", "--locked"]))?;
    let targets = capture(command(root, "cargo").args(["+nightly", "fuzz", "list"]))?;
    let mut failed = Vec::new();
    for target in std::str::from_utf8(&targets.stdout)?
        .lines()
        .filter(|line| !line.is_empty())
    {
        if run_command(command(root, "cargo").args([
            "+nightly",
            "fuzz",
            "run",
            target,
            "--",
            "-max_total_time=60",
            "-timeout=15",
        ]))
        .is_err()
        {
            failed.push(target);
        }
    }
    if !failed.is_empty() {
        return Err(format!("Fuzz 失败 {}", failed.join(", ")).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::host_required;

    #[test]
    fn classifies_integration_changes_by_path() {
        assert!(!host_required(b"crates/cm-runtime/src/manifest/mod.rs\0"));
        assert!(host_required(b"README.md\0integration/codex/series\0"));
        assert!(host_required(b"crates/cm-runtime/src/ui/render.rs\0"));
        assert!(host_required(b"crates/cm-codex/src/lib.rs\0"));
        assert!(host_required(b"upstream.toml\0"));
        assert!(!host_required(b"integration-old/codex/series\0"));
    }
}
