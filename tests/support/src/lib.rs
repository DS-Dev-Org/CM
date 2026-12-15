//! 运行时测试共用的临时 home、Host 身份与进程夹具。

mod responses;

pub use responses::{MockResponse, MockResponses};

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use tempfile::TempDir;

pub struct TempHome(TempDir);

impl TempHome {
    pub fn new() -> io::Result<Self> {
        let directory = tempfile::Builder::new().prefix("cm-test-home-").tempdir()?;
        let dirs = fs::DirBuilder::new();
        let mut files = fs::OpenOptions::new();
        #[cfg(unix)]
        let dirs = {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            let mut dirs = dirs;
            dirs.mode(0o700);
            files.mode(0o600);
            dirs
        };
        for subdir in ["mods", "store", "generations"] {
            dirs.create(directory.path().join(subdir))?;
        }
        files
            .create_new(true)
            .write(true)
            .open(directory.path().join(".cm-owner"))?
            .write_all(b"{\"schema_version\":1,\"domain\":\"cm.home.v1\"}\n")?;
        Ok(Self(directory))
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

pub struct FixtureIdentity;

impl FixtureIdentity {
    pub fn record() -> Value {
        json!({
            "host_build_id": format!("sha256:{}", "a".repeat(64)),
            "host_api_version": "0.10.0",
            "capabilities": [],
            "abis": []
        })
    }
}

pub fn build_test_mod(name: &str) -> Result<PathBuf, Box<dyn Error>> {
    static BUILDS: OnceLock<Mutex<BTreeMap<String, PathBuf>>> = OnceLock::new();

    if name.is_empty()
        || !name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        return Err(format!("无效的测试 mod 名称 {name:?}").into());
    }

    let mut builds = BUILDS.get_or_init(Mutex::default).lock()?;
    if let Some(path) = builds.get(name) {
        return Ok(path.clone());
    }
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let filename = format!(
        "{}{}{}",
        std::env::consts::DLL_PREFIX,
        name.replace('-', "_"),
        std::env::consts::DLL_SUFFIX,
    );
    let target = if let Some(prebuilt) = std::env::var_os("CM_TEST_MODS_TARGET_DIR") {
        PathBuf::from(prebuilt)
    } else {
        let target = tests.parent().unwrap().join("target/cm-test-mods");
        fs::create_dir_all(&target)?;
        let lock = fs::File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(target.join(format!("{name}.lock")))?;
        lock.lock()?;
        // nextest 的同一轮测试（包括原生子进程）共享一个生成结果。
        let stamp = target.join(format!("{name}.run"));
        let run = std::env::var("NEXTEST_RUN_ID")
            .ok()
            .filter(|id| !id.is_empty());
        if run.is_none()
            || fs::read_to_string(&stamp).ok() != run
            || !target.join("debug").join(&filename).is_file()
        {
            let manifest = tests.join("mods").join(name).join("Cargo.toml");
            let output = Command::new(env!("CARGO"))
                .current_dir(manifest.parent().unwrap())
                .args(["build", "--locked", "--lib", "--manifest-path"])
                .arg(manifest)
                .arg("--target-dir")
                .arg(&target)
                .env_remove("CARGO_BUILD_TARGET")
                .output()?;
            if !output.status.success() {
                return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
            }
            fs::write(stamp, run.unwrap_or_default())?;
        }
        target
    };
    let library = target.join("debug").join(filename);
    if !library.is_file() {
        return Err(format!("缺少测试 mod 产物 {}", library.display()).into());
    }
    builds.insert(name.to_owned(), library.clone());
    Ok(library)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_home_owns_its_directories() {
        let path = {
            let home = TempHome::new().unwrap();
            assert!(home.path().join("mods").is_dir());
            assert!(home.path().join(".cm-owner").is_file());
            assert!(home.path().join("generations").is_dir());
            home.path().to_owned()
        };
        assert!(!path.exists());
    }

    #[test]
    fn fixture_has_stable_identity() {
        let record = FixtureIdentity::record();
        assert_eq!(record, FixtureIdentity::record());
        assert_eq!(record["host_build_id"].as_str().unwrap().len(), 71);
    }

    #[test]
    fn builds_one_artifact_for_repeated_requests() {
        let first = build_test_mod("example-tool").unwrap();
        assert_eq!(first, build_test_mod("example-tool").unwrap());
        assert!(build_test_mod("../example-tool").is_err());
    }
}
