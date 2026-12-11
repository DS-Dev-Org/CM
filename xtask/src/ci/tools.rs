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
    let downloads = root.join(XTASK_TARGET_DIR).join("ci-tools");
    fs::create_dir_all(&downloads)?;
    let archive = downloads.join(&name);
    let check = |path: &Path| -> Result {
        let actual = format!("{:x}", Sha256::digest(fs::read(path)?));
        if actual != platform.sccache_sha256 {
            return Err(format!(
                "{name} SHA-256 校验失败，预期 {}，实际 {actual}",
                platform.sccache_sha256
            )
            .into());
        }
        Ok(())
    };
    if archive.is_file() {
        check(&archive)?;
    } else {
        let download = tempfile::Builder::new()
            .prefix(".sccache-")
            .tempfile_in(&downloads)?
            .into_temp_path();
        let url = format!(
            "https://github.com/mozilla/sccache/releases/download/v{SCCACHE_VERSION}/{name}"
        );
        run_command(
            command(root, "curl")
                .args(["--proto", "=https", "-fLsS", "--retry", "2", "--output"])
                .arg(&download)
                .arg(url),
        )?;
        check(&download)?;
        download.persist(&archive)?;
    }

    let installed = sccache(root, platform);
    let destination = installed.parent().ok_or("无法定位 sccache 工具目录")?;
    fs::create_dir_all(destination)?;
    let staging = tempfile::tempdir_in(destination)?;
    let binary = installed.file_name().ok_or("无法定位 sccache 文件名")?;
    let member = PathBuf::from(format!(
        "sccache-v{SCCACHE_VERSION}-{}",
        platform.sccache_target
    ))
    .join(binary);
    run_command(
        command(root, "tar")
            .arg("-xf")
            .arg(&archive)
            .arg("-C")
            .arg(staging.path())
            .arg(member.to_string_lossy().replace('\\', "/")),
    )?;
    let executable = staging.path().join(member);
    if !executable.is_file() {
        return Err(format!("归档缺少 sccache 可执行文件 {}", executable.display()).into());
    }
    fs::rename(executable, installed)?;
    Ok(())
}
