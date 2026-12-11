// SPDX-License-Identifier: Apache-2.0

#![cfg(all(
    target_arch = "x86_64",
    any(target_os = "linux", target_os = "windows")
))]

use codex_modloader_abi::layout::{ENUMS, STRUCTS};
use std::fmt::Write as _;
use std::path::Path;
use std::process::{Command, Output};

fn succeeded(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn c_header_matches_each_rust_field() {
    let mut checks = String::new();
    let mut expected = Vec::new();
    for ty in STRUCTS {
        writeln!(checks, "TYPE({});", ty.name).unwrap();
        expected.push(format!("{} {} {}", ty.name, ty.size, ty.align));
        for field in ty.fields {
            writeln!(checks, "FIELD({}, {});", ty.name, field.name).unwrap();
            expected.push(format!(
                "{}.{} {} {}",
                ty.name, field.name, field.offset, field.size
            ));
        }
    }
    for ty in ENUMS {
        writeln!(checks, "TYPE({});", ty.name).unwrap();
        expected.push(format!("{} 4 4", ty.name));
        for (variant, value) in ty.values {
            writeln!(checks, "VALUE({}, {});", ty.name, variant).unwrap();
            expected.push(format!("{}::{variant} {value}", ty.name));
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path();
    std::fs::write(path.join("layout-checks.inc"), checks).unwrap();
    std::fs::write(path.join("layout.c"), include_bytes!("layout.c")).unwrap();
    let binary = path.join(format!("layout{}", std::env::consts::EXE_SUFFIX));
    let include = Path::new(env!("CARGO_MANIFEST_DIR")).join("include");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let version = succeeded(Command::new(rustc).arg("-vV").output().unwrap());
    let target = version
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .unwrap();
    let compiler = cc::Build::new()
        .host(target)
        .target(target)
        .opt_level(0)
        .cargo_metadata(false)
        .get_compiler();
    let mut command = compiler.to_command();
    command.current_dir(path);
    if compiler.is_like_msvc() {
        command
            .args(["/utf-8", "/std:c11", "/W4", "/WX", "/I"])
            .arg(include);
        command.args(["layout.c", "/Felayout.exe"]);
    } else {
        command
            .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-I"])
            .arg(include);
        command.arg("layout.c").arg("-o").arg(&binary);
    }
    succeeded(command.output().unwrap());
    let layout = succeeded(Command::new(binary).output().unwrap());
    let actual = layout.lines().collect::<Vec<_>>();
    assert_eq!(actual.len(), expected.len(), "C 布局输出行数");
    for (c, rust) in actual.into_iter().zip(expected) {
        assert_eq!(c, rust, "C 与 Rust 布局不一致");
    }
}
