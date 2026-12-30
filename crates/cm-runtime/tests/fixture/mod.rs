// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 在私有目录中构造可被宿主正常发现的 .cmod 夹具。
use cm_runtime::{config, host, pack_cmod, runtime::Hub};
use cm_test_support::{TempHome, build_test_mod};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

pub fn theme(home: &Path, id: &str) -> PathBuf {
    use std::fs;

    let temp = TempHome::new().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("mod.toml"),
        format!(
            r##"format_version=4
id="{id}"
kind="sdk"
version="1.0.0"
cm_api="^1.0"
[compat]
abi_major=1
abi_minor_min=0
abi_minor_max=0
host_api_min="0.0.0"
required_capabilities=["ui.theme"]
[provenance]
repository="https://example.org/test"
revision="0000000000000000000000000000000000000000"
license="MIT"
release_notes="theme"
[[contributions]]
kind="theme"
id="colors"
capability="ui.theme"
resource="ui.theme"
[contributions.styles."diff.added"]
fg="#123456"
"##
        ),
    )
    .unwrap();
    let (name, data) = pack_cmod(dir).unwrap();
    let path = home.join("mods").join(name);
    fs::write(&path, data).unwrap();
    path
}

// 同一测试进程只读一次已构建的动态库。各场景自行写入资源、清单和归档。
pub(super) struct NativeBase {
    pub name: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

pub(super) static NATIVE: LazyLock<NativeBase> = LazyLock::new(|| {
    let path = build_test_mod("example-tool").unwrap();
    let bytes = std::fs::read(&path).unwrap();
    NativeBase {
        name: path.file_name().unwrap().to_str().unwrap().to_owned(),
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        bytes,
    }
});

pub struct Package {
    _root: TempHome,
    pub home: PathBuf,
    pub archive: PathBuf,
}

pub(super) struct Timing(&'static str, u128, std::time::Instant);

impl Timing {
    pub(super) fn start(stage: &'static str) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        Self(stage, now.as_micros(), std::time::Instant::now())
    }
}

impl Drop for Timing {
    fn drop(&mut self) {
        use std::io::Write;
        let Some(dir) = std::env::var_os("CM_TEST_TRACES") else {
            return;
        };
        let file = PathBuf::from(dir).join(format!("fixture-{}.csv", std::process::id()));
        let line = format!(
            "{},{},{},{}\n",
            self.0,
            self.1,
            self.2.elapsed().as_micros(),
            u8::from(!std::thread::panicking())
        );
        if let Err(e) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .and_then(|mut f| f.write_all(line.as_bytes()))
        {
            eprintln!("夹具计量未完成 {e}");
        }
    }
}

pub fn fixture(mode: &str, reentrant: bool) -> Package {
    let setup = Timing::start("prepare");
    let root = TempHome::new().unwrap();
    let mut parent = root.path().to_path_buf();
    if cfg!(windows) {
        let canonical = std::fs::canonicalize(&parent).unwrap();
        let path = canonical.to_str().unwrap();
        parent = Path::new(path.strip_prefix(r"\\?\").unwrap_or(path)).to_owned();
    }
    let home = parent.join("cm");
    cm_runtime::runtime::create_home(&home).unwrap();
    let source = parent.join("source");
    std::fs::create_dir(&source).unwrap();
    let base = LazyLock::force(&NATIVE);
    drop(setup);
    let copy = Timing::start("copy");
    let name = &base.name;
    std::fs::write(source.join(name), &base.bytes).unwrap();
    drop(copy);
    let generate = Timing::start("generate");
    let (target, cpu, system) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => (
            "x86_64-pc-windows-msvc",
            "x86-64",
            "windows_min = '10.0.19041'",
        ),
        ("windows", "aarch64") => (
            "aarch64-pc-windows-msvc",
            "armv8-a",
            "windows_min = '10.0.19041'",
        ),
        ("linux", "x86_64") if cfg!(target_env = "musl") => {
            ("x86_64-unknown-linux-musl", "x86-64", "")
        }
        ("linux", "x86_64") => ("x86_64-unknown-linux-gnu", "x86-64", "glibc_min = '2.17'"),
        ("linux", "aarch64") if cfg!(target_env = "musl") => {
            ("aarch64-unknown-linux-musl", "armv8-a", "")
        }
        ("linux", "aarch64") => ("aarch64-unknown-linux-gnu", "armv8-a", "glibc_min = '2.17'"),
        ("macos", "x86_64") => ("x86_64-apple-darwin", "x86-64", ""),
        ("macos", "aarch64") => ("aarch64-apple-darwin", "armv8-a", ""),
        _ => unreachable!(),
    };
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let system = {
        let _ = system;
        let actual = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) }
            .to_str()
            .unwrap();
        format!("glibc_min = '{actual}'")
    };
    let api = if mode == "wrong-abi" { "^99.0" } else { "^1.0" };
    std::fs::write(source.join("mode.txt"), mode).unwrap();
    let manifest = format!(
        r#"
format_version = 4
id = "example"
version = "1.0.0"
kind = "sdk"
cm_api = "{api}"
reentrant = {reentrant}
[binary]
path = "{name}"
size = {}
sha256 = "{}"
target = "{target}"
cpu = "{cpu}"
entry = "cm_mod_entry"
{system}
[compat]
abi_major = 1
abi_minor_min = 0
abi_minor_max = 0
host_api_min = "0.0.0"
required_capabilities = ["runtime.tool.v1"]
[[contributions]]
id = "echo"
kind = "tool"
resource = "example__echo"
capability = "runtime.tool.v1"
description = "Echo input."
parameters = {{type="object"}}
[[resources]]
path = "mode.txt"
size = {}
sha256 = "{:x}"
[provenance]
repository = "https://example.org/test"
revision = "{}"
license = "MIT"
release_notes = "Example fixture"
"#,
        base.bytes.len(),
        base.sha256,
        mode.len(),
        Sha256::digest(mode.as_bytes()),
        "e".repeat(40)
    );
    let manifest = if mode.starts_with("state-") {
        manifest.replace(
            r#"required_capabilities = ["runtime.tool.v1"]"#,
            r#"required_capabilities = ["runtime.tool.v1","state.files.v1"]
[state]
owner = "example"
schema = "notes"
version = 1
preserve = true"#,
        )
    } else {
        manifest
    };
    let manifest = if mode == "panic-wrap" {
        manifest
            .replace("runtime.tool.v1", "tool.edit")
            .replace("id = \"echo\"", "id = \"panic-wrap\"")
            .replace("kind = \"tool\"", "kind = \"tool_around\"")
            .replace("resource = \"example__echo\"", "resource = \"view_image\"")
            .replace(
                "description = \"Echo input.\"\nparameters = {type=\"object\"}\n",
                "",
            )
    } else {
        manifest
    };
    let version = match mode {
        "release-two" | "restart-two" => "1.1.0",
        "release-three" => "1.2.0",
        _ => "1.0.0",
    };
    let mut manifest = manifest.replace("1.0.0\"", &format!("{version}\""));
    if mode.starts_with("restart-") {
        manifest.insert_str(0, "reload = \"restart\"\n");
    }
    std::fs::write(source.join("mod.toml"), manifest).unwrap();
    drop(generate);
    let pack = Timing::start("archive");
    let (name, bytes) =
        pack_cmod(&source).unwrap_or_else(|error| panic!("packing fixture: {}", error.message));
    assert!(name.starts_with(&format!("example-{version}-")) && !name.ends_with("-any.cmod"));
    let archive = home.join("mods").join(name);
    std::fs::write(&archive, bytes).unwrap();
    drop(pack);
    host::bind_launch("0.1.0", "0.175.0", &home).unwrap();
    Package {
        _root: root,
        home,
        archive,
    }
}

pub async fn load(package: &Package) -> Result<Hub, cm_runtime::LoadError> {
    let _timer = Timing::start("load");
    Hub::load(&package.home, &config::Options::default()).await
}

pub const WAIT: Duration = Duration::from_secs(4);

pub fn clean_child(args: &[&str]) -> std::process::ExitStatus {
    if let ["--exact", name, ..] = args {
        assert_eq!(
            std::thread::current().name(),
            Some(*name),
            "子进程必须运行当前用例"
        );
    }
    // DLL 映射在子进程结束后才释放，由父进程回收临时副本。
    let root = TempHome::new().unwrap();
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    for name in [
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "LD_AUDIT",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
    ] {
        cmd.env_remove(name);
    }
    cmd.env("CM_TEST_NATIVE_CHILD", "1")
        .env("TEMP", root.path())
        .env("TMP", root.path())
        .env("TMPDIR", root.path())
        .args(args)
        .status()
        .unwrap()
}
