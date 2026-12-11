// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::env;
use std::fs;
use std::io::Write;
use std::path::Path;

use super::{Platform, Result, capture, command, run_command};

const UPSTREAM: &str = "target/upstream/codex/codex-rs";
const OUTPUT: &str = "target/ci-output";

pub(super) fn prepare(root: &Path, platform: &Platform) -> Result {
    let version = capture(command(root, "rustc").arg("-vV"))?;
    let version = std::str::from_utf8(&version.stdout)?;
    if !version
        .lines()
        .any(|line| line.strip_prefix("host: ") == Some(platform.host))
    {
        return Err(format!(
            "{} 要求原生工具链 {}\n{version}",
            platform.name, platform.host
        )
        .into());
    }
    crate::upstream::run(root, "sync")?;
    let upstream = root.join(UPSTREAM);
    let toolchain = upstream_toolchain(&upstream)?;
    run_command(command(&upstream, "rustup").args([
        "toolchain",
        "install",
        &toolchain,
        "--profile",
        "minimal",
    ]))?;
    if let Some(target) = platform.target() {
        run_command(command(root, "arch").args(["-x86_64", "/usr/bin/true"]))?;
        run_command(command(&upstream, "rustup").args([
            "target",
            "add",
            "--toolchain",
            &toolchain,
            target,
        ]))?;
    }
    Ok(())
}

pub(super) fn run(root: &Path, platform: &Platform) -> Result {
    if let Some(image) = platform.image
        && env::var("AUDITWHEEL_POLICY").as_deref() != Ok("manylinux_2_28")
    {
        let mount = format!("{}:/cm", root.display());
        let uid = local_id(root, "-u")?;
        let gid = local_id(root, "-g")?;
        let mut docker = command(root, "docker");
        docker.args(["run", "--rm"]);
        if let Ok(memory) = env::var("CM_CI_DOCKER_MEMORY") {
            docker.arg(format!("--memory={memory}"));
        }
        return run_command(docker.args([
            "--volume",
            &mount,
            "--env",
            &format!("CM_CI_UID={uid}"),
            "--env",
            &format!("CM_CI_GID={gid}"),
            "--env",
            "GH_TOKEN",
            "--env",
            "CARGO_BUILD_JOBS",
            "--env",
            "CARGO_TARGET_DIR=/cm/target/ci-bootstrap",
            "--workdir",
            "/cm",
            image,
            "bash",
            "xtask/src/ci/setup.sh",
            platform.host,
            "cargo",
            "xtask",
            "ci",
            platform.name,
        ]));
    }
    // Workers prepare the checkout before restoring build caches.
    if env::var("CM_CI_PREPARED").as_deref() != Ok(platform.name) {
        prepare(root, platform)?;
    }

    let upstream = root.join(UPSTREAM);
    let start = std::time::Instant::now();
    let version = env::var("CM_CI_MBX_VERSION").ok();
    let cargo = if version.is_some() { "mbx" } else { "cargo" };
    let build = build_and_package(root, &upstream, platform, cargo);
    if let Some(version) = version
        && let Err(error) =
            super::workers::write_mbx_stats(root, &upstream, &version, start.elapsed())
    {
        if build.is_ok() {
            return Err(error);
        }
        eprintln!("采集 mbx 统计失败：{error}");
    }
    build?;
    println!(
        "{} 完成，耗时 {:.1} 秒",
        platform.name,
        start.elapsed().as_secs_f64()
    );
    std::io::stdout().flush()?;
    Ok(())
}

fn build_and_package(root: &Path, upstream: &Path, platform: &Platform, cargo: &str) -> Result {
    let windows = platform.host.contains("windows");
    let scratch = windows
        .then(|| tempfile::tempdir_in(root.join("target")))
        .transpose()?;
    let mut test = command(root, cargo);
    test.args(["test", "--workspace", "--locked"]);
    test.env("CARGO_TARGET_DIR", root.join("target/ci-workspace"));
    test.env("CARGO_PROFILE_TEST_DEBUG", "0");
    test.env("CARGO_INCREMENTAL", "0");
    if let Some(scratch) = &scratch {
        // Snapshot tests pin directories that other fixtures open for syncing.
        test.env("RUST_TEST_THREADS", "1");
        test.envs([("TEMP", scratch.path()), ("TMP", scratch.path())]);
    }
    run_command(&mut test)?;

    let target_dir = upstream.join("target");
    let mut build = command(upstream, cargo);
    build.env("RUSTUP_TOOLCHAIN", upstream_toolchain(upstream)?);
    build.args([
        "build",
        "--locked",
        "--release",
        "-p",
        "codex-cli",
        "--bin",
        "cm",
    ]);
    build.env("CARGO_TARGET_DIR", &target_dir);
    build.env("CARGO_PROFILE_RELEASE_DEBUG", "0");
    build.env("CARGO_PROFILE_RELEASE_LTO", "false");
    build.env("CARGO_PROFILE_RELEASE_STRIP", "symbols");
    if let Some(target) = platform.target() {
        build.args(["--target", target]);
    }
    run_command(&mut build)?;

    let name = if windows { "cm.exe" } else { "cm" };
    let binary = match platform.target() {
        Some(target) => target_dir.join(target),
        None => target_dir,
    }
    .join("release")
    .join(name);
    let output = root.join(OUTPUT);
    fs::create_dir_all(&output)?;
    let staging = tempfile::tempdir_in(&output)?;
    let staged_binary = staging.path().join(name);
    fs::copy(&binary, &staged_binary)?;
    if platform.image.is_some() {
        verify_glibc(root, &staged_binary)?;
    }

    let mut smoke = command(root, if windows { "python" } else { "python3" });
    smoke
        .args([
            "integration/codex/tests/host_smoke.py",
            "--target",
            platform.reference,
        ])
        .arg(&staged_binary);
    if let Some(scratch) = &scratch {
        smoke.envs([("TEMP", scratch.path()), ("TMP", scratch.path())]);
    }
    run_command(&mut smoke)?;

    for document in ["LICENSE-APACHE", "LICENSE-MIT", "LICENSE-MPL", "NOTICE"] {
        fs::copy(root.join(document), staging.path().join(document))?;
    }

    let archive = tempfile::NamedTempFile::new_in(&output)?.into_temp_path();
    run_command(
        command(root, "tar")
            .arg("-czf")
            .arg(archive.strip_prefix(root)?)
            .arg("-C")
            .arg(staging.path())
            .arg("."),
    )?;
    archive.persist(output.join(format!("cm-{}.tar.gz", platform.name)))?;

    Ok(())
}

fn upstream_toolchain(upstream: &Path) -> Result<String> {
    let file = fs::read_to_string(upstream.join("rust-toolchain.toml"))?;
    let table = toml::from_str::<toml::Table>(&file)?;
    table
        .get("toolchain")
        .and_then(|value| value.get("channel"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or("上游未固定 Rust 工具链".into())
}

fn local_id(root: &Path, flag: &str) -> Result<u32> {
    let output = capture(command(root, "id").arg(flag))?;
    Ok(std::str::from_utf8(&output.stdout)?.trim().parse()?)
}

fn verify_glibc(root: &Path, binary: &Path) -> Result {
    let dynamic = capture(command(root, "objdump").arg("-p").arg(binary))?;
    if !std::str::from_utf8(&dynamic.stdout)?
        .lines()
        .any(|line| line.split_whitespace().eq(["NEEDED", "libc.so.6"]))
    {
        return Err("cm 必须动态链接 glibc".into());
    }

    let symbols = capture(command(root, "objdump").arg("-T").arg(binary))?;
    glibc_symbols(std::str::from_utf8(&symbols.stdout)?)
}

fn glibc_symbols(symbols: &str) -> Result {
    let mut seen = false;
    for field in symbols.split_whitespace() {
        let Some(version) = field.trim_matches(['(', ')']).strip_prefix("GLIBC_") else {
            continue;
        };
        seen = true;
        let parts = version
            .split('.')
            .map(str::parse::<u16>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !(2..=3).contains(&parts.len()) || parts.as_slice() > &[2, 28, 0] {
            return Err(format!("不符合 glibc 2.28 基线的版本 GLIBC_{version}").into());
        }
    }
    if !seen {
        return Err("未找到 glibc 动态符号版本".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::glibc_symbols;

    #[test]
    fn glibc_symbol_limit() {
        assert!(glibc_symbols("DF *UND* (GLIBC_2.28) statx\nDF *UND* (GLIBC_2.2.5) free").is_ok());
        assert!(glibc_symbols("DF *UND* (GLIBC_2.34) pthread_create").is_err());
        assert!(glibc_symbols("DF *UND* (GLIBC_PRIVATE) symbol").is_err());
        assert!(glibc_symbols("no version").is_err());
    }
}
