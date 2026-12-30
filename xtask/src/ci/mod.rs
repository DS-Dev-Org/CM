// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::error::Error;
use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};

mod approval;
mod author_jobs;
mod authority;
mod batch;
mod benchmark;
mod build;
mod cache;
mod cpu;
mod environment;
mod fingerprint;
mod manual;
mod metrics;
pub(crate) use metrics::measure_command;
mod plan;
mod render;
mod reports;
mod route;
mod rust_tests;
mod tools;
mod workers;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const CACHE_GENERATION: &str = "g1";
const SCCACHE_VERSION: &str = "0.21.0";
const SCCACHE_DIR: &str = "target/ci-sccache";
const XTASK_TARGET_DIR: &str = "target-xtask";
const MBX_VERSION: &str = include_str!("mbx-version.txt");
const SCCACHE_MACOS_ARM64_SHA256: &str =
    "64d017986906adbec6cadbae46d3c43ede9ce9a330c5a79fc4f00aaa80abecb1";

struct Platform {
    name: &'static str,
    runner: &'static str,
    host: &'static str,
    reference: &'static str,
    image: Option<&'static str>,
    sccache_target: &'static str,
    sccache_sha256: &'static str,
    sccache_size: &'static str,
    cargo_home: &'static str,
}

const PLATFORMS: &[Platform] = &[
    Platform {
        name: "linux-x64",
        runner: "ubuntu-26.04",
        host: "x86_64-unknown-linux-gnu",
        reference: "x86_64-unknown-linux-musl",
        image: Some("quay.io/pypa/manylinux_2_28_x86_64:latest"),
        sccache_target: "x86_64-unknown-linux-musl",
        sccache_sha256: "178e37c0b0d48f8f95f72b6ea9e1f2c1327be93822dc98de36d25c851dc65c80",
        sccache_size: "1536M",
        cargo_home: "~/.cargo",
    },
    Platform {
        name: "linux-arm64",
        runner: "ubuntu-26.04-arm",
        host: "aarch64-unknown-linux-gnu",
        reference: "aarch64-unknown-linux-musl",
        image: Some("quay.io/pypa/manylinux_2_28_aarch64:latest"),
        sccache_target: "aarch64-unknown-linux-musl",
        sccache_sha256: "3665b29aa28a6bf40eb13cbc559a0597822d3cf6c868015de1dacd8372266918",
        sccache_size: "1536M",
        cargo_home: "~/.cargo",
    },
    Platform {
        name: "windows-x64",
        runner: "windows-2025",
        host: "x86_64-pc-windows-msvc",
        reference: "x86_64-pc-windows-msvc",
        image: None,
        sccache_target: "x86_64-pc-windows-msvc",
        sccache_sha256: "1a2b19e68170ce500784a9d252c2a63eeca37fe5649bccb6a6bc681072241a34",
        sccache_size: "1536M",
        cargo_home: "C:/cmc",
    },
    Platform {
        name: "windows-arm64",
        runner: "windows-11-arm",
        host: "aarch64-pc-windows-msvc",
        reference: "aarch64-pc-windows-msvc",
        image: None,
        sccache_target: "aarch64-pc-windows-msvc",
        sccache_sha256: "988c9033f0f3eef86bc999729eed1f24ab5ccac0e6f749605549e609f8f70c72",
        sccache_size: "1536M",
        cargo_home: "C:/cmc",
    },
    Platform {
        name: "macos-arm64",
        runner: "macos-26",
        host: "aarch64-apple-darwin",
        reference: "aarch64-apple-darwin",
        image: None,
        sccache_target: "aarch64-apple-darwin",
        sccache_sha256: SCCACHE_MACOS_ARM64_SHA256,
        sccache_size: "1536M",
        cargo_home: "~/.cargo",
    },
    Platform {
        name: "macos-x64",
        runner: "macos-26",
        host: "aarch64-apple-darwin",
        reference: "x86_64-apple-darwin",
        image: None,
        sccache_target: "aarch64-apple-darwin",
        sccache_sha256: SCCACHE_MACOS_ARM64_SHA256,
        sccache_size: "1536M",
        cargo_home: "~/.cargo",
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

    fn test_environment(&self) -> serde_json::Value {
        serde_json::json!({
            "runner": self.runner,
            "container": self.image,
            "host": self.host,
            "target": self.target().unwrap_or(self.host),
        })
    }

    fn sccache_filename(&self) -> String {
        let extension = if self.host.ends_with("-windows-msvc") {
            "zip"
        } else {
            "tar.gz"
        };
        format!(
            "sccache-v{SCCACHE_VERSION}-{}.{extension}",
            self.sccache_target
        )
    }

    fn dependency_paths(&self) -> String {
        let cargo = self.cargo_home;
        format!(
            "{cargo}/registry/index\n{cargo}/registry/cache\n{cargo}/git/db\ncm/{XTASK_TARGET_DIR}"
        )
    }
}

fn command(root: &Path, program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.current_dir(root);
    cpu::current().configure(&mut command);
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
    authority::check(args)?;
    match args {
        [cmd] if cmd == "lanes" => {
            let python = if cfg!(windows) { "python" } else { "python3" };
            run_command(command(root, python)
                .args(["-I", "-B", "-X", "utf8", "xtask/src/ci/lanes.py"])
                .env("CM_LANE_BINDINGS", workers::mapping::inventory()?)
                .arg(std::env::current_exe()?))
        }
        [cmd,target] if cmd=="verify-test-move"=>build::verify_move(root,Platform::find(target)?),
        [cmd, target] if cmd == "verify-preparation" => build::verify_matrix(root,Platform::find(target)?),
        [cmd, revision] if cmd=="source-inputs" => {
            println!("{}",fingerprint::git::expected(root,revision)?);
            Ok(())
        }
        [cmd, target] if cmd == "fingerprints" => fingerprint::preview(root,Platform::find(target)?),
        [command, options @ ..] if command=="manual" => manual::select(root,options),
        [command, scope] if command=="schedule" && scope=="pr" => batch::schedule(root,false),
        [command] if command=="cancel-tests" => batch::schedule(root,true),
        [command, scope] if command=="schedule" && scope=="manual" => manual::queue(root),
        [command,number,quick] if command == "pr-plan" => {
            println!("{}",batch::prepare(root,number.parse()?,quick.parse()?,None)?);
            Ok(())
        }
        [command,number] if command == "preflight" => {
            let candidate = approval::inspect(root,number.parse()?)?;
            println!("{}",serde_json::to_string(&candidate)?);
            Ok(())
        }
        [name, action, options @ ..] if name == "workers" => workers::manage::run(root,action,options),
        [action] if action == "fuzz" => fuzz(root),
        [action] if action == "runtime-bench" => benchmark::run(root),
        [action,base] if action=="render-plan" => render::plan(root,base),
        [action] if action=="render-bench" => render::run(root),
        [action, platform] if action == "nextest" => tools::prepare_nextest(root,Platform::find(platform)?),
        [action] if action == "examples" => {
            let here=PLATFORMS.iter().find(|p|p.host.starts_with(std::env::consts::ARCH) && p.name.starts_with(std::env::consts::OS)).ok_or("未知原生平台")?;
            rust_tests::quick(root,here,true)
        },
        [action,platform] if action=="mod-host-tests"=> {
            let target = Platform::find(platform)?;
            tools::prepare_nextest(root, target)?;
            rust_tests::mod_host(root, target)
        }
        [action,platform] if action=="rust-tests"=> {
            let target = Platform::find(platform)?;
            metrics::quick(root, target.name, "rust-tests", || rust_tests::quick(root, target, false))?;
            rust_tests::mod_host(root, target)
        }
        [action, base, merge] if action=="host-plan" => {
            println!("{}",serde_json::to_string(&route::diff(root,base,merge)?)?);
            Ok(())
        }
        [action, platform] if action == "test-mods" => {
            let target = Platform::find(platform)?;
            metrics::quick(root, target.name, "test-mods", || build::quick_mods(root, target))
        }
        [action, platform] if action == "prepare" => {
            build::prepare(root, Platform::find(platform)?)
        }
        [action, repository, platform, kind, flag] if action == "render-shell" && flag == "--test" => {
            print!("{}", workers::render_test(repository, Platform::find(platform)?, kind.parse()?)?);
            Ok(())
        }
        [action, repository, platform, kind] if action == "render-shell" => {
            let yaml = workers::render(repository, Platform::find(platform)?, kind.parse()?)?;
            print!("{yaml}");
            Ok(())
        }
        [action, repository] if action == "check-shells" => workers::check_shells(root, repository),
        [action, platform, kind, options @ ..] if action == "dispatch-plan" => {
            plan::print(root, Platform::find(platform)?, kind.parse()?, options)
        }
        [action, kind] if action == "dispatch" => workers::dispatch(root, kind.parse()?, None, &[]),
        [action, platform, kind, options @ ..] if action == "dispatch" => workers::dispatch(
            root,
            kind.parse()?,
            Some(Platform::find(platform)?),
            options,
        ),
        [action, kind] if action == "worker-names" => workers::worker_names(kind.parse()?),
        [action] if action == "wait" => workers::wait(root),
        [action] if action == "report" => workers::report(root),
        [action, mode, cold, warm] if action == "performance" && mode == "author-pair" => {
            let python = if cfg!(windows) { "python" } else { "python3" };
            run_command(command(root, python).args([
                "-I",
                "-B",
                "-X",
                "utf8",
                "xtask/src/ci/author_pair.py",
                cold,
                warm,
            ]))
        }
        [action, mode, file, flags @ ..] if action=="performance" && mode=="compare" &&
            (flags.is_empty() || flags==["--confirmed"]) => {
                let python = if cfg!(windows) { "python" } else { "python3" };
                run_command(command(root,python)
                    .args(["-I","-B","-X","utf8","xtask/src/ci/performance.py","compare",file])
                    .args(flags))
            }
        [action, options @ ..] if action == "storage" => storage(root, options),
        [action, options @ ..] if action == "cache" => cache::run(root, options),
        [platform, options @ ..] if PLATFORMS.iter().any(|p| p.name == platform) => {
            build::run(root, Platform::find(platform)?, options)
        }
        _ => Err(concat!(
            "用法 cargo xtask ci <平台> [--stage setup,compile,test,smoke,package,report] [--suites 名称列表|failed] ",
            "[--cache sccache|mbx|none]、ci prepare <平台>、ci fuzz、",
            "ci pr-plan <PR> <quick-run>、ci render-shell <组织/CM> <平台> <standard|mbx> [--test]、",
            "ci workers status|check|diff|sync、ci check-shells <组织/CM>、ci dispatch[-plan] <平台> <standard|mbx>、ci dispatch-plan <平台> <standard|mbx> --test <请求.json>、",
            "ci cache <list|usage|prune|compare>、ci storage <status|list|usage|analyze|prune|reconcile|report>、",
            "ci performance compare <配对.json> [--confirmed]、",
            "ci performance author-pair <冷报告.json> <热报告.json>",
        )
        .into()),
    }
}

fn storage(root: &Path, options: &[String]) -> Result {
    let python = if cfg!(windows) { "python" } else { "python3" };
    run_command(
        command(root, python)
            .args(["-I", "-B", "-X", "utf8", "xtask/src/ci/storage.py"])
            .args(options),
    )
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
fn plan_fixture() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    std::fs::write(
        root.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.95.0\"\n",
    )
    .unwrap();
    std::fs::write(root.join("Cargo.lock"), "version = 4\n").unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=CM",
            "-c",
            "user.email=ci@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "fixture",
        ],
        vec!["tag", "v1.0.0", "--no-sign"],
    ] {
        capture(command(root, "git").args(args)).unwrap();
    }
    repo
}
