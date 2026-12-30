// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{Platform, Result, SCCACHE_VERSION, XTASK_TARGET_DIR, command, run_command};

pub(super) fn sccache(root: &Path, platform: &Platform) -> PathBuf {
    let binary = if platform.host.ends_with("-windows-msvc") {
        "sccache.exe"
    } else {
        "sccache"
    };
    root.join("target/ci-tools")
        .join(platform.sccache_filename())
        .join(binary)
}

pub(super) fn install(root: &Path, platform: &Platform) -> Result {
    let name = platform.sccache_filename();
    let url =
        format!("https://github.com/mozilla/sccache/releases/download/v{SCCACHE_VERSION}/{name}");
    let member = format!(
        "sccache-v{SCCACHE_VERSION}-{}/sccache{}",
        platform.sccache_target,
        std::env::consts::EXE_SUFFIX
    );
    unpack(
        root,
        &name,
        &url,
        platform.sccache_sha256,
        &member,
        &sccache(root, platform),
    )?;
    prepare_nextest(root, platform)
}

pub(super) const NEXTEST_VERSION: &str = "0.9.152";

fn release(platform: &Platform) -> Result<(&'static str, &'static str)> {
    if platform.reference.ends_with("-apple-darwin") {
        return Ok((
            "universal-apple-darwin",
            "2fadf57df4243e691f088ee3bff4f4ab9af16da0c95a1db84b5cb1685e098a76",
        ));
    }
    let target = platform.sccache_target;
    let sha = match target {
        "aarch64-pc-windows-msvc" => {
            "dfdfc60a235866dbd5330102194e8f9f4fe06a2c34f6810b79c3c7e768c718e3"
        }
        "aarch64-unknown-linux-musl" => {
            "f168dbfe9c9c3a4b247cf10d9c260f3dac90a1373f5c4b1bfd3b0b8ac8d77095"
        }
        "x86_64-pc-windows-msvc" => {
            "0384fc89a5a547d4fd5e183fcc101d31dba2837feafd8e64d5ea003a0ddb1941"
        }
        "x86_64-unknown-linux-musl" => {
            "521c5f790ed07ee69d0a88403d9d86a8c8ab27977f12fc73f22aa4e7e14a0f71"
        }
        _ => return Err(format!("尚未登记 {} 的 nextest 归档", platform.name).into()),
    };
    Ok((target, sha))
}

pub(super) fn nextest(root: &Path) -> PathBuf {
    root.join("target/ci-tools/nextest")
        .join(format!("cargo-nextest{}", std::env::consts::EXE_SUFFIX))
}

fn runner_host(platform: &Platform) -> &str {
    if platform.reference.ends_with("-apple-darwin") {
        platform.reference
    } else {
        platform.sccache_target
    }
}

fn rosetta_toolchain(root: &Path, platform: &Platform) -> Result<String> {
    Ok(format!(
        "{}-{}",
        super::build::upstream_toolchain(root)?,
        platform.reference
    ))
}

// Host 仍由原生编译器交叉编译。测试、过程宏和用于生成夹具的 cargo-cm
// 要在同一个工具链里运行，不能让 x64 Host 收到 ARM64 夹具。
pub(super) fn test_environment(
    root: &Path,
    platform: &Platform,
    cmd: &mut std::process::Command,
) -> Result {
    if platform.workspace_target() == platform.host {
        return Ok(());
    }
    let toolchain = rosetta_toolchain(root, platform)?;
    let found = super::capture(command(root, "rustup").args([
        "which",
        "--toolchain",
        &toolchain,
        "cargo",
    ]))?;
    let cargo = Path::new(std::str::from_utf8(&found.stdout)?.trim());
    let bin = cargo.parent().ok_or("找不到 x64 工具链")?;
    let previous = cmd
        .get_envs()
        .find_map(|(key, value)| (key == "PATH").then_some(value).flatten())
        .map(|v| v.to_owned())
        .or_else(|| std::env::var_os("PATH"))
        .ok_or("缺少 PATH")?;
    let path = std::env::join_paths(
        std::iter::once(bin.to_owned()).chain(std::env::split_paths(&previous)),
    )?;
    cmd.env("PATH", path)
        .env("RUSTUP_TOOLCHAIN", toolchain)
        .env("CARGO", cargo)
        .env("RUSTC", bin.join("rustc"))
        .env("RUSTDOC", bin.join("rustdoc"));
    Ok(())
}

pub(super) fn prepare_nextest(root: &Path, platform: &Platform) -> Result {
    let started = std::time::Instant::now();
    let (target, sha) = release(platform)?;
    let name = format!("cargo-nextest-{NEXTEST_VERSION}-{target}.tar.gz");
    let url = format!(
        "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-{NEXTEST_VERSION}/{name}"
    );
    let member = format!("cargo-nextest{}", std::env::consts::EXE_SUFFIX);
    let installed = nextest(root);
    unpack(root, &name, &url, sha, &member, &installed)?;
    if platform.reference.ends_with("-apple-darwin") {
        let arch = if platform.target().is_some() {
            "x86_64"
        } else {
            "arm64"
        };
        if platform.target().is_some() {
            run_command(command(root, "rustup").args([
                "toolchain",
                "install",
                &rosetta_toolchain(root, platform)?,
                "--profile",
                "minimal",
                "--force-non-host",
            ]))?;
        }
        // 从已校验的通用归档只取所需架构，防止 ARM64 父进程启动错误切片。
        let thin = installed.with_extension("thin");
        run_command(
            command(root, "lipo")
                .arg(&installed)
                .args(["-thin", arch, "-output"])
                .arg(&thin),
        )?;
        fs::rename(thin, &installed)?;
        let mut rustc = command(root, "rustc");
        test_environment(root, platform, &mut rustc)?;
        let stdout = super::capture(rustc.arg("-vV"))?.stdout;
        if !std::str::from_utf8(&stdout)?
            .lines()
            .any(|s| s.strip_prefix("host: ") == Some(platform.reference))
        {
            return Err("测试工具链实际架构不符".into());
        }
        println!(
            "CM test architecture runner={} tests={} rosetta={}",
            platform.host,
            platform.reference,
            platform.target().is_some()
        );
    }
    fs::write(
        installed.with_extension("sha256"),
        super::fingerprint::hash_file(&installed)?,
    )?;
    let path = std::env::join_paths(
        std::iter::once(installed.parent().unwrap().to_owned()).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )),
    )?;
    let mut cargo = command(root, "cargo");
    cargo.env("PATH", path);
    test_environment(root, platform, &mut cargo)?;
    let output = super::capture(cargo.args(["nextest", "--version"]))?;
    let version = String::from_utf8(output.stdout)?;
    validate_version(&version, runner_host(platform))?;
    println!(
        "{} {version}归档 {name} SHA-256 {sha}，准备 {} ms",
        platform.name,
        started.elapsed().as_millis()
    );
    Ok(())
}

fn validate_version(version: &str, target: &str) -> Result {
    if !version.starts_with(&format!("cargo-nextest {NEXTEST_VERSION} "))
        || !version
            .lines()
            .any(|line| line == format!("host: {target}"))
    {
        return Err(format!(
            "nextest 版本或架构不符，要求 {NEXTEST_VERSION} {target}，实际 {version}"
        )
        .into());
    }
    Ok(())
}

pub(super) fn runner(root: &Path, platform: &Platform) -> Result<std::process::Command> {
    let installed = nextest(root);
    check(
        &installed,
        &fs::read_to_string(installed.with_extension("sha256"))?,
    )?;
    let mut cmd = command(root, installed);
    cmd.arg("nextest");
    let version = super::capture(cmd.arg("--version"))?;
    validate_version(&String::from_utf8(version.stdout)?, runner_host(platform))?;
    let mut cmd = command(root, nextest(root));
    cmd.arg("nextest");
    Ok(cmd)
}

fn check(path: &Path, sha: &str) -> Result {
    let actual = format!("{:x}", Sha256::digest(fs::read(path)?));
    if actual != sha {
        return Err(format!(
            "{} SHA-256 校验失败，预期 {sha}，实际 {actual}",
            path.display()
        )
        .into());
    }
    Ok(())
}

fn unpack(root: &Path, name: &str, url: &str, sha: &str, member: &str, installed: &Path) -> Result {
    let downloads = root.join(XTASK_TARGET_DIR).join("ci-tools");
    fs::create_dir_all(&downloads)?;
    let archive = downloads.join(name);
    if archive.is_file() {
        check(&archive, sha)?;
    } else {
        let download = tempfile::Builder::new()
            .prefix(".tool-")
            .tempfile_in(&downloads)?
            .into_temp_path();
        run_command(
            command(root, "curl")
                .args(["--proto", "=https", "-fLsS", "--retry", "2", "--output"])
                .arg(&download)
                .arg(url),
        )?;
        check(&download, sha)?;
        download.persist(&archive)?;
    }
    let destination = installed.parent().ok_or("无法定位工具目录")?;
    fs::create_dir_all(destination)?;
    let staging = tempfile::tempdir_in(destination)?;
    run_command(
        command(root, "tar")
            .arg("-xf")
            .arg(&archive)
            .arg("-C")
            .arg(staging.path())
            .arg(member),
    )?;
    let executable = staging.path().join(member);
    if !executable.is_file() {
        return Err(format!("归档缺少可执行文件 {}", executable.display()).into());
    }
    fs::rename(executable, installed)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_nextest_archive_is_shared_but_runner_architecture_is_not() {
        let arm = Platform::find("macos-arm64").unwrap();
        let x64 = Platform::find("macos-x64").unwrap();
        assert_eq!(release(arm).unwrap(), release(x64).unwrap());
        let arm_build =
            format!("cargo-nextest {NEXTEST_VERSION} (build)\nhost: aarch64-apple-darwin\n");
        validate_version(&arm_build, runner_host(arm)).unwrap();
        assert!(validate_version(&arm_build, runner_host(x64)).is_err());
        validate_version(&arm_build.replace("aarch64", "x86_64"), runner_host(x64)).unwrap();
    }

    #[test]
    fn missing_broken_or_wrong_version_cannot_start() {
        let dir = tempfile::tempdir().unwrap();
        let platform = Platform::find("windows-x64").unwrap();
        assert!(runner(dir.path(), platform).is_err());
        let path = dir.path().join("broken");
        fs::write(&path, b"broken").unwrap();
        let (target, sha) = release(platform).unwrap();
        assert!(
            check(&path, sha)
                .unwrap_err()
                .to_string()
                .contains("SHA-256")
        );
        let output = format!("cargo-nextest {NEXTEST_VERSION} (build)\nhost: {target}\n");
        validate_version(&output, target).unwrap();
        assert!(validate_version(&output.replace(NEXTEST_VERSION, "0.9.1"), target).is_err());
        assert!(validate_version(&output, "wrong").is_err());
    }
}
