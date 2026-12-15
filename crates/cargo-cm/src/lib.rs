// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! CM 的 mod 作者命令。不加载生成的动态库。

mod metadata;
mod pack;
#[path = "fs/sys.rs"]
mod sys;
pub use sys::directory;

use std::{env, fs, path::Path, process::Command};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const LICENSE: &str = include_str!("../../../templates/mod/LICENSE");
const NOTICE: &str = include_str!("../../codex-modloader/NOTICE");
const HELP: &str = "cargo cm new <name>\ncargo cm test\ncargo cm pack\ncargo cm check [file.cmod]";

fn new(name: &str) -> Result<()> {
    let root = Path::new(name);
    if !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || name.len() > 64
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_".contains(&c))
        || matches!(
            name,
            "cm" | "core"
                | "con"
                | "nul"
                | "aux"
                | "prn"
                | "test"
                | "build"
                | "deps"
                | "examples"
                | "incremental"
        )
    {
        return Err("expected a lowercase package name".into());
    }
    let mut cargo = include_str!("../../../templates/mod/Cargo.toml.in").to_owned();
    // 首次发布前，源码安装和 CI 可显式选择同一份本地 SDK。
    if let Some(sdk) = env::var_os("CM_SDK_PATH") {
        let path = Path::new(&sdk).canonicalize()?;
        if !path.join("Cargo.toml").is_file() {
            return Err("CM_SDK_PATH: missing Cargo.toml".into());
        }
        let path = toml::Value::String(path.to_str().ok_or("CM_SDK_PATH must be UTF-8")?.into())
            .to_string();
        cargo = cargo
            .replace(
                "codex-modloader = \"1\"",
                &format!("codex-modloader = {{ path = {path} }}"),
            )
            .replace("version = \"1\",", &format!("path = {path},"));
    }
    fs::create_dir(root)?;
    fs::create_dir(root.join("src"))?;
    fs::create_dir(root.join(".cargo"))?;
    for (file, content) in [
        ("Cargo.toml", cargo.as_str()),
        (
            ".cargo/config.toml",
            include_str!("../../../templates/mod/.cargo/config.toml"),
        ),
        (
            "src/lib.rs",
            include_str!("../../../templates/mod/src/lib.rs"),
        ),
        ("mod.toml", include_str!("../../../templates/mod/mod.toml")),
        ("LICENSE", LICENSE),
        (
            "README.md",
            include_str!("../../../templates/mod/README.md"),
        ),
    ] {
        fs::write(root.join(file), content.replace("{{name}}", name))?;
    }
    println!("Created {name}");
    Ok(())
}

fn cargo() -> Command {
    Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

fn test() -> Result<i32> {
    let binary = format!("cargo-nextest{}", env::consts::EXE_SUFFIX);
    for directory in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let path = env::current_dir()?.join(directory).join(&binary);
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let status = Command::new(&path)
            .args(["nextest", "run"])
            .status()
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if !status.success() {
            return Ok(exit_code(status));
        }
        // 模板只生成 cdylib，直接传 --doc 会被 Cargo 拒绝。
        let metadata = cargo()
            .args(["metadata", "--format-version=1", "--no-deps"])
            .stderr(std::process::Stdio::inherit())
            .output()?;
        if !metadata.status.success() {
            return Ok(exit_code(metadata.status));
        }
        let data: serde_json::Value = serde_json::from_slice(&metadata.stdout)?;
        let selected = data["workspace_default_members"]
            .as_array()
            .ok_or("missing default members")?;
        let mut docs = cargo();
        docs.args(["test", "--doc"]);
        let mut any = false;
        for pkg in data["packages"].as_array().ok_or("missing packages")? {
            if selected.contains(&pkg["id"])
                && pkg["targets"]
                    .as_array()
                    .ok_or("missing targets")?
                    .iter()
                    .any(|target| target["doctest"] == true)
            {
                docs.arg("-p")
                    .arg(pkg["name"].as_str().ok_or("missing package name")?);
                any = true;
            }
        }
        return if any {
            Ok(exit_code(docs.status()?))
        } else {
            Ok(0)
        };
    }
    Ok(exit_code(cargo().arg("test").status()?))
}

pub fn run(mut args: Vec<String>) -> Result<i32> {
    if args.first().is_some_and(|s| s == "cm") {
        args.remove(0);
    }
    let action: Result<()> = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["new", name] => new(name),
        ["pack"] => pack::project(false),
        ["test"] => return test(),
        ["check"] => pack::project(true),
        ["check", path] => {
            let input = env::current_dir()?.join(path);
            let parent = directory(input.parent().ok_or("missing archive directory")?)?;
            cm_runtime::author::check_archive(
                &parent.join(input.file_name().ok_or("missing archive name")?),
            )?;
            println!("Checked {path}");
            Ok(())
        }
        [] | ["-h" | "--help"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(HELP.into()),
    };
    action?;
    Ok(0)
}
