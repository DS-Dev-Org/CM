// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::{Fixture, Pin, Result, fs};

const MUSL: &str = ".github/scripts/install-musl-build-tools.sh";
const RELEASE: &str = ".github/workflows/rust-release.yml";

// 改动单独的上游提交并更新锁定标签。工作区保留旧检出，防止检查误读旧版本。
fn reject(path: &str, change: Option<(&str, &str)>, reason: &str) -> Result<()> {
    let fixture = Fixture::new()?;
    let file = fixture.source.join(path);
    let original = fs::read_to_string(&file)?;
    if let Some((from, to)) = change {
        let changed = original.replacen(from, to, 1);
        assert_ne!(changed, original);
        fs::write(&file, changed)?;
    } else {
        fs::remove_file(&file)?;
    }
    Fixture::commit(&fixture.source, "release upgrade")?;
    fixture.pin("rust-v1.1.0")?;
    let pin = Pin::load(fixture.root.path())?;
    let error = fixture.run("check").unwrap_err().to_string();
    for part in [pin.commit.as_str(), path, "阻断对齐", reason] {
        assert!(error.contains(part), "{error}");
    }
    assert!(!error.contains("private-value"));
    assert_eq!(fs::read_to_string(fixture.repo.join(path))?, original);
    Ok(())
}

#[test]
fn rejects_missing_release_script() -> Result<()> {
    reject(MUSL, None, "缺少或无法读取")
}

#[test]
fn rejects_lost_target_even_when_matrix_size_is_unchanged() -> Result<()> {
    let change = ("- x86_64-apple-darwin", "- riscv64-apple-darwin");
    reject(RELEASE, Some(change), "缺少目标 x86_64-apple-darwin")
}

#[test]
fn hides_unknown_and_duplicate_target_names() -> Result<()> {
    let item = "          - private-value\n";
    let first = format!("target:\n{item}");
    let second = format!("{first}{item}");
    let key = "target:\n";
    reject(RELEASE, Some((key, &first)), "第 1 项目标未经核对")?;
    reject(RELEASE, Some((key, &second)), "第 2 项目标重复")
}

#[test]
fn rejects_unknown_primary_binaries_and_wrong_bwrap_selection() -> Result<()> {
    let extra = ("codex codex-", "codex private-value codex-");
    let darwin = ("codex codex-", "codex bwrap codex-");
    let linux = (" bwrap\"", "\"");
    for change in [extra, darwin, linux] {
        reject(RELEASE, Some(change), "未识别的 primary.binaries")?;
    }
    let missing = ("    continue\n", "");
    let reason = "无法确认主命令跳过单独构建的 bwrap";
    reject(RELEASE, Some(missing), reason)
}

#[test]
fn rejects_unknown_release_arguments() -> Result<()> {
    let path = ".github/workflows/rust-release-windows.yml";
    let change = ("--timings \"", "--future=private-value \"");
    reject(path, Some(change), "未识别的 Cargo 发行命令或参数")?;
    let msvc = ("+crt-static", "+crt-static private-value");
    reject("codex-rs/.cargo/config.toml", Some(msvc), "rustflags")?;
    let flags = ("--addrsig", "--addrsig -Cfuture=private-value");
    reject(MUSL, Some(flags), "link_flags")
}

#[test]
fn rejects_replaced_linker_even_if_gcc_probe_is_unchanged() -> Result<()> {
    let change = ("$(command -v musl-gcc)", "$(command -v clang)");
    let reason = "musl_linker 工具或导出变化";
    reject(MUSL, Some(change), reason)?;
    let original = r#"zig_bin="$(command -v zig)""#;
    for name in ["musl_linker", "zig_bin"] {
        let changed = format!("{original}\n  export {name}=private-value");
        reject(MUSL, Some((original, &changed)), reason)?;
    }
    Ok(())
}
