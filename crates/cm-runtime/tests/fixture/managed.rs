// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 将当前集成测试程序放进有完整清单的临时包，用正常的 Host 身份校验进入管理路径。
use cm_test_support::TempHome;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

pub struct Harness {
    _root: TempHome,
    pub exe: PathBuf,
    pub home: PathBuf,
}

impl Harness {
    pub fn new() -> Self {
        let root = TempHome::new().unwrap();
        let path = fs::canonicalize(root.path()).unwrap();
        let path = Path::new(path.to_str().unwrap().trim_start_matches(r"\\?\"));
        let package = path.join("package");
        let suffix = env::consts::EXE_SUFFIX;
        let name = format!("bin/cm{suffix}");
        let exe = package.join(&name);
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(env::current_exe().unwrap(), &exe).unwrap();
        let mut components = vec![
            name,
            format!("bin/codex-code-mode-host{suffix}"),
            format!("codex-path/rg{suffix}"),
            "cm-host.json".into(),
            "dependency-inventory.json".into(),
            "licenses/test".into(),
        ];
        if cfg!(windows) {
            components.extend([
                "codex-resources/codex-command-runner.exe".into(),
                "codex-resources/codex-windows-sandbox-setup.exe".into(),
            ]);
        } else if cfg!(target_os = "linux") {
            components.push("codex-resources/bwrap".into())
        } else if cfg!(target_os = "macos") {
            components.extend([
                "bin/codex-exec-server".into(),
                "codex-resources/voice/bin/codex-voice-host".into(),
            ]);
        }
        let mut files = Vec::new();
        for path in components {
            let file = package.join(&path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            if path == "cm-host.json" {
                let record = json!({"host_build_id":"fixture","host_api_version":"0.1.0","codex_version":"0.175.0",
                    "host_release_id":"lifecycle-test","capabilities":cm_runtime::ext::capabilities(),"abis":[]});
                fs::write(&file, record.to_string()).unwrap();
            } else if file != exe {
                fs::write(&file, b"fixture").unwrap()
            }
            let sha = format!("{:x}", Sha256::digest(fs::read(&file).unwrap()));
            files.push(
                json!({"path":path,"mode":if file==exe{"100755"}else{"100644"},"sha256":sha}),
            );
        }
        fs::write(
            package.join("cm-runtime-files.json"),
            json!({"schema_version":1,"files":files,"system_files":[]}).to_string(),
        )
        .unwrap();
        let home = path.join("profile");
        Self {
            exe,
            home,
            _root: root,
        }
    }

    pub fn child(&self, test: &str) -> Command {
        child(&self.exe, &self.home, test)
    }
}

pub fn child(exe: &Path, home: &Path, test: &str) -> Command {
    let mut cmd = Command::new(exe);
    for name in [
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "LD_AUDIT",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
    ] {
        cmd.env_remove(name);
    }
    let scratch = home.parent().unwrap().join("child-temp");
    fs::create_dir_all(&scratch).unwrap();
    cmd.env("TEMP", &scratch)
        .env("TMP", &scratch)
        .env("TMPDIR", &scratch)
        .env("CM_FIXTURE_HOME", home)
        .args(["--exact", test, "--nocapture"]);
    cmd
}

pub fn start(test: &str) -> Option<PathBuf> {
    if let Some(home) = env::var_os("CM_FIXTURE_HOME") {
        cm_runtime::host::bind_launch("0.1.0", "0.175.0", Path::new(&home)).unwrap();
        return Some(home.into());
    }
    assert_eq!(
        std::thread::current().name(),
        Some(test),
        "子进程必须运行当前用例"
    );
    let h = Harness::new();
    assert!(h.child(test).status().unwrap().success());
    None
}
