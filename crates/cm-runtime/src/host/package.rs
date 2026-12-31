// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Complete distribution preflight, before any native Mod entry.
use std::fs;
use std::io::Read;
#[cfg(not(windows))]
use std::os::unix::fs::MetadataExt;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::LoadError;
#[cfg(target_env = "musl")]
pub use crate::fs::MUSL_LOADER;
use crate::loader;

const ENTRYPOINT: &str = if cfg!(windows) {
    "bin/cm.exe"
} else {
    "bin/cm"
};
const EXECUTABLE: &str = if cfg!(windows) { "cm.exe" } else { "cm" };

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    schema_version: u32,
    files: Vec<Entry>,
    system_files: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    mode: String,
    sha256: String,
}

impl Entry {
    fn under(&self, root: &Path) -> PathBuf {
        // 清单按 / 记名。先检查原始相对路径，再使用系统分隔符打开每一级目录。
        #[cfg(windows)]
        let path = self.path.replace('/', "\\");
        #[cfg(not(windows))]
        let path = &self.path;
        root.join(path)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DevelopmentPackage {
    version: String,
    target: String,
    entrypoint: String,
}

fn relative(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.contains('\\')
        && Path::new(value)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn same_build_inode(executable: &Path, original: &Path) -> bool {
    #[cfg(windows)]
    return match (file_identity(executable), file_identity(original)) {
        (Ok(actual), Ok(built)) => {
            actual.information.regular && actual.information.identity == built.information.identity
        }
        _ => false,
    };
    #[cfg(not(windows))]
    match (fs::metadata(executable), fs::metadata(original)) {
        (Ok(actual), Ok(built)) => {
            actual.is_file() && (actual.dev(), actual.ino()) == (built.dev(), built.ino())
        }
        _ => false,
    }
}

fn same_development_copy(executable: &Path, root: &Path, original: &Path) -> bool {
    if !original.is_file() {
        return false;
    }
    let Ok(file) = fs::File::open(root.join("codex-package.json")) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file.take(4097).read_to_end(&mut bytes).is_err() || bytes.len() > 4096 {
        return false;
    }
    let Ok(package) = serde_json::from_slice::<DevelopmentPackage>(&bytes) else {
        return false;
    };
    if package.version != "0.0.0"
        || package.target != loader::TARGET
        || package.entrypoint != ENTRYPOINT
    {
        return false;
    }
    matches!(
        (
            loader::executable_hash(executable),
            loader::executable_hash(original)
        ),
        (Ok(actual), Ok(built)) if actual == built
    )
}

pub fn preflight() -> Result<(), LoadError> {
    validate(true)
}

#[cfg(feature = "mod-host-prototype")]
pub fn worker_preflight() -> Result<(), LoadError> {
    crate::profile::validate_loader_environment()?;
    validate(false)
}

#[cfg(feature = "mod-host-prototype")]
pub fn worker_process_image() -> std::io::Result<PathBuf> {
    loader::current_executable()
}

#[cfg(feature = "mod-host-prototype")]
static WORKER_PARENT: std::sync::OnceLock<ManagedHost> = std::sync::OnceLock::new();

#[cfg(feature = "mod-host-prototype")]
pub(crate) fn in_worker() -> bool {
    WORKER_PARENT.get().is_some()
}

/// 工作程序自身仍按清单核验，原生包的兼容信息使用同包 cm 的身份。
#[cfg(feature = "mod-host-prototype")]
pub fn bind_worker(expected_inventory: &[u8; 32]) -> Result<(), LoadError> {
    use sha2::{Digest, Sha256};
    let invalid = || LoadError::input("host_identity", "", "unverified worker package");
    let exe = loader::current_executable().map_err(|_| invalid())?;
    let root = exe.parent().and_then(Path::parent).ok_or_else(invalid)?;
    let name = format!("bin/cm-mod-host{}", std::env::consts::EXE_SUFFIX);
    if exe != root.join(&name) {
        return Err(invalid());
    }
    let stamp = file_identity(&exe)?;
    let (bytes, pin) = loader::read_input(&root.join("cm-runtime-files.json"), 4 * 1024 * 1024)
        .map_err(|_| invalid())?;
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    let inventory: Inventory = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if digest != *expected_inventory
        || !inventory
            .files
            .iter()
            .any(|e| e.path == name && e.mode == "100755")
    {
        return Err(invalid());
    }
    validate_at(&exe, false)?;
    let parent = root.join(ENTRYPOINT);
    let hash = loader::executable_hash(&parent).map_err(|_| invalid())?;
    let identity = launch_record(&parent, &hash)?;
    pin.revalidate().map_err(|_| invalid())?;
    if stamp != file_identity(&exe)? {
        return Err(invalid());
    }
    super::bind(identity)?;
    super::EXECUTABLE.set(stamp).map_err(|_| invalid())?;
    WORKER_PARENT
        .set(ManagedHost {
            executable: parent,
            executable_sha256: hash,
            inventory_sha256: pin.sha256().to_owned(),
            target: loader::TARGET.into(),
        })
        .map_err(|_| invalid())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedHost {
    pub executable: std::path::PathBuf,
    pub executable_sha256: String,
    pub inventory_sha256: String,
    pub target: String,
}

impl ManagedHost {
    pub(crate) fn protected_root(&self) -> Result<&Path, String> {
        if self.inventory_sha256 == loader::hash(b"cm.standalone.v1") {
            Ok(&self.executable)
        } else {
            self.executable
                .parent()
                .and_then(Path::parent)
                .ok_or("missing Host root".into())
        }
    }
}

pub(crate) fn managed_identity() -> Result<ManagedHost, LoadError> {
    let executable = loader::current_executable()
        .map_err(|e| LoadError::input("package", "", &e.to_string()))?;
    let identity = super::HostIdentity::read(&executable)?;
    if identity.build_id == format!("sha256:{}", identity.executable_sha256)
        && !packaged(&executable)?
    {
        return Ok(ManagedHost {
            executable,
            executable_sha256: identity.executable_sha256,
            inventory_sha256: loader::hash(b"cm.standalone.v1"),
            target: loader::TARGET.into(),
        });
    }
    validate(false)?;
    let inventory = executable
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| LoadError::input("package", "", "missing package root"))?
        .join("cm-runtime-files.json");
    let (_, pin) = loader::read_input(&inventory, 4 * 1024 * 1024)
        .map_err(|e| LoadError::input("package", "", &e))?;
    Ok(ManagedHost {
        executable_sha256: identity.executable_sha256,
        executable,
        inventory_sha256: pin.sha256().to_owned(),
        target: loader::TARGET.into(),
    })
}

fn validate(allow_development: bool) -> Result<(), LoadError> {
    let executable = loader::current_executable()
        .map_err(|error| LoadError::new("package", false, &error.to_string()))?;
    validate_at(&executable, allow_development)
}

pub(crate) fn validate_at(executable: &Path, allow_development: bool) -> Result<(), LoadError> {
    validate_members(executable, allow_development, None)
}

fn validate_members(
    executable: &Path,
    allow_development: bool,
    cached: Option<(&ManagedHost, &VerifiedHost)>,
) -> Result<(), LoadError> {
    let result = (|| -> Result<(), String> {
        let root = executable
            .parent()
            .and_then(Path::parent)
            .ok_or("missing package root")?;
        // Upstream integration tests install copies of the 0.0.0 development CLI.
        if let Some(target) = option_env!("CARGO_TARGET_DIR").filter(|_| allow_development) {
            let original = Path::new(target)
                .join(loader::TARGET)
                .join("dev-small")
                .join(EXECUTABLE);
            if same_build_inode(executable, &original)
                || same_development_copy(executable, root, &original)
            {
                return Ok(());
            }
        }
        let mut bytes = Vec::new();
        fs::File::open(root.join("cm-runtime-files.json"))
            .map_err(|error| format!("cm-runtime-files.json: {error}"))?
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("package inventory exceeds limit".into());
        }
        if let Some((host, _)) = cached
            && loader::hash(&bytes) != host.inventory_sha256
        {
            return Err("Host inventory changed".into());
        }
        let inventory: Inventory =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if inventory.schema_version != 1
            || inventory.files.len() > 4096
            || inventory.system_files.len() > 256
        {
            return Err("unsupported package inventory".into());
        }
        let mut paths = std::collections::BTreeSet::new();
        for (index, entry) in inventory.files.iter().enumerate() {
            if !relative(&entry.path) || !paths.insert(entry.path.as_str()) {
                return Err("invalid/duplicate package path".into());
            }
            let path = entry.under(root);
            if let Some((_, cache)) = cached
                && cache.files.get(index + 1)
                    == Some(&file_identity(&path).map_err(|e| e.to_string())?)
            {
                continue;
            }
            let metadata =
                fs::symlink_metadata(&path).map_err(|error| format!("{}: {error}", entry.path))?;
            let hash = if cfg!(not(windows)) && entry.mode == "120000" && metadata.is_symlink() {
                let target = fs::read_link(&path).map_err(|error| error.to_string())?;
                if target.is_absolute()
                    || !fs::canonicalize(&path)
                        .map_err(|error| error.to_string())?
                        .starts_with(root)
                {
                    return Err("package link escapes root".into());
                }
                loader::hash(target.as_os_str().as_encoded_bytes())
            } else if ["100644", "100755"].contains(&entry.mode.as_str()) && metadata.is_file() {
                #[cfg(not(windows))]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if (metadata.permissions().mode() & 0o111 != 0) != (entry.mode == "100755") {
                        return Err(format!("package mode mismatch: {}", entry.path));
                    }
                }
                loader::executable_hash(&path)?
            } else {
                return Err(format!("unsupported package file: {}", entry.path));
            };
            if hash != entry.sha256 {
                return Err(format!("package digest mismatch: {}", entry.path));
            }
        }
        #[cfg(not(windows))]
        let required = [
            ENTRYPOINT,
            "bin/codex-code-mode-host",
            #[cfg(target_os = "linux")]
            "codex-resources/bwrap",
            #[cfg(target_os = "macos")]
            "bin/codex-exec-server",
            #[cfg(target_os = "macos")]
            "codex-resources/voice/bin/codex-voice-host",
            "codex-path/rg",
            "cm-host.json",
            "dependency-inventory.json",
        ];
        #[cfg(windows)]
        let required = [
            ENTRYPOINT,
            "bin/codex-code-mode-host.exe",
            "codex-path/rg.exe",
            "codex-resources/codex-command-runner.exe",
            "codex-resources/codex-windows-sandbox-setup.exe",
            "cm-host.json",
            "dependency-inventory.json",
        ];
        for required in required {
            if !paths.contains(required) {
                return Err(format!("missing required component: {required}"));
            }
        }
        if !paths.iter().any(|path| path.starts_with("licenses/")) {
            return Err("missing licenses".into());
        }
        for name in &inventory.system_files {
            if !Path::new(name).is_absolute() || name.contains("..") || !Path::new(name).is_file() {
                return Err(format!("missing runtime dependency: {name}"));
            }
        }
        Ok(())
    })();
    result.map_err(|message| LoadError::new("package", false, &message))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg(not(windows))]
pub(super) struct FileIdentity {
    path: PathBuf,
    device: u64,
    inode: u64,
    size: u64,
    mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[cfg(windows)]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct FileIdentity {
    path: PathBuf,
    information: loader::Information,
}

#[cfg(windows)]
pub(super) fn file_identity(path: &Path) -> Result<FileIdentity, LoadError> {
    let invalid = || {
        LoadError::input(
            "upgrade_package",
            "",
            "missing or unsafe Host package member",
        )
    };
    let metadata = fs::symlink_metadata(path).map_err(|_| invalid())?;
    let handle = if metadata.is_dir() {
        loader::open_directory(path).map_err(|_| invalid())?
    } else {
        let directory =
            loader::open_directory(path.parent().ok_or_else(invalid)?).map_err(|_| invalid())?;
        loader::open_at(&directory, path.file_name().ok_or_else(invalid)?, false)
            .map_err(|_| invalid())?
    };
    Ok(FileIdentity {
        path: path.into(),
        information: loader::information(&handle).map_err(|_| invalid())?,
    })
}

#[cfg(not(windows))]
pub(super) fn file_identity(path: &Path) -> Result<FileIdentity, LoadError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| LoadError::input("upgrade_package", "", "missing Host package member"))?;
    Ok(FileIdentity {
        path: path.into(),
        device: metadata.dev(),
        inode: metadata.ino(),
        size: metadata.len(),
        mode: metadata.mode(),
        modified: (metadata.mtime(), metadata.mtime_nsec()),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
    })
}

pub(super) fn packaged(executable: &Path) -> Result<bool, LoadError> {
    let Some(bin) = executable
        .parent()
        .filter(|bin| bin.file_name() == Some(std::ffi::OsStr::new("bin")))
    else {
        return Ok(false);
    };
    let root = bin
        .parent()
        .ok_or_else(|| LoadError::input("package", "", "missing package root"))?;
    for name in ["cm-host.json", "cm-runtime-files.json"] {
        match root.join(name).symlink_metadata() {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(LoadError::input("package", "", &e.to_string())),
        }
    }
    Ok(false)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifiedHost {
    identity: super::HostIdentity,
    files: Vec<FileIdentity>,
}

impl VerifiedHost {
    pub(crate) fn capture(host: &ManagedHost) -> Result<Option<Self>, LoadError> {
        if loader::current_executable().ok().as_ref() != Some(&host.executable) {
            return Ok(None);
        }
        let identity = super::HostIdentity::read(&host.executable)?;
        let files = if packaged(&host.executable)? {
            let pin = PackagePin::capture(host)?;
            let mut identity_in_package = pin.identity;
            if identity_in_package.codex_version.is_none() {
                identity_in_package
                    .codex_version
                    .clone_from(&identity.codex_version);
            }
            if identity_in_package != identity {
                return Err(LoadError::input(
                    "host_identity",
                    "",
                    "Host package differs from process",
                ));
            }
            pin.members
        } else {
            vec![file_identity(&host.executable)?]
        };
        Ok(Some(Self { identity, files }))
    }

    // 旧版程序由调用方独立指定。只比对来源，不向调用方返回可绑定的 Host 身份。
    #[cfg(feature = "mod-host-prototype")]
    pub(crate) fn verify_source(
        &self,
        host: &ManagedHost,
        program: &Path,
        target: &str,
    ) -> Result<(), LoadError> {
        let invalid = || LoadError::input("host_identity", "", "invalid migration source");
        if !program.is_absolute() || host.executable != program {
            return Err(invalid());
        }
        let mut pin = PackagePin::capture_for(host, target)?;
        // from_record 默认使用本进程目标。这里只比较已核对的旧目标。
        pin.identity.target.clone_from(&host.target);
        if pin.identity.codex_version.is_none() {
            pin.identity
                .codex_version
                .clone_from(&self.identity.codex_version);
        }
        if self.identity != pin.identity || self.files != pin.members {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn verify(&self, host: &ManagedHost) -> Result<&super::HostIdentity, LoadError> {
        let invalid = || LoadError::input("host_identity", "", "managed Host verification failed");
        let executable = loader::current_executable().map_err(|_| invalid())?;
        #[cfg(feature = "mod-host-prototype")]
        let executable = if let Some(parent) = WORKER_PARENT.get() {
            if host != parent || super::EXECUTABLE.get() != Some(&file_identity(&executable)?) {
                return Err(invalid());
            }
            parent.executable.clone()
        } else {
            executable
        };
        if executable != host.executable
            || host.target != loader::TARGET
            || host.executable_sha256 != self.identity.executable_sha256
            || self.identity.target != host.target
            || !loader::digest(&host.executable_sha256)
        {
            return Err(invalid());
        }
        if packaged(&executable)? {
            validate_members(&executable, false, Some((host, self)))?;
        } else if host.inventory_sha256 != loader::hash(b"cm.standalone.v1")
            || self.identity.build_id != format!("sha256:{}", host.executable_sha256)
            || (self.files != [file_identity(&executable)?]
                && loader::executable_hash(&executable).map_err(|_| invalid())?
                    != host.executable_sha256)
        {
            return Err(invalid());
        }
        Ok(&self.identity)
    }
}

pub(super) fn launch_record(
    executable: &Path,
    digest: &str,
) -> Result<super::HostIdentity, LoadError> {
    let invalid = || LoadError::input("host_identity", "", "invalid Host package metadata");
    let root = executable
        .parent()
        .and_then(Path::parent)
        .ok_or_else(invalid)?;
    let (bytes, inventory_pin) =
        loader::read_input(&root.join("cm-runtime-files.json"), 4 * 1024 * 1024)
            .map_err(|_| invalid())?;
    let inventory: Inventory = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let (bytes, pin) =
        loader::read_input(&root.join("cm-host.json"), 4 * 1024 * 1024).map_err(|_| invalid())?;
    if inventory.schema_version != 1
        || inventory.files.len() > 4096
        || !inventory
            .files
            .iter()
            .any(|e| e.path == ENTRYPOINT && e.sha256 == digest)
        || !inventory
            .files
            .iter()
            .any(|e| e.path == "cm-host.json" && e.sha256 == pin.sha256())
        || executable != root.join(ENTRYPOINT)
    {
        return Err(invalid());
    }
    inventory_pin.revalidate().map_err(|_| invalid())?;
    pin.revalidate().map_err(|_| invalid())?;
    super::HostIdentity::from_record(
        &serde_json::from_slice(&bytes).map_err(|_| invalid())?,
        digest.to_owned(),
    )
}

pub(crate) struct PackagePin {
    host: ManagedHost,
    inventory: loader::InputPin,
    members: Vec<FileIdentity>,
    pub identity: crate::runtime_plan::HostIdentity,
    pub release_id: String,
}

impl PackagePin {
    pub(crate) fn capture(host: &ManagedHost) -> Result<Self, LoadError> {
        Self::capture_for(host, loader::TARGET)
    }

    fn capture_for(host: &ManagedHost, target: &str) -> Result<Self, LoadError> {
        let invalid =
            || LoadError::input("upgrade_package", "", "Host identity or package changed");
        if host.target != target
            || !loader::digest(&host.executable_sha256)
            || !loader::digest(&host.inventory_sha256)
            || host.executable.file_name() != Some(std::ffi::OsStr::new(EXECUTABLE))
            || host.executable.parent().and_then(Path::file_name)
                != Some(std::ffi::OsStr::new("bin"))
        {
            return Err(invalid());
        }
        let root = host
            .executable
            .parent()
            .and_then(Path::parent)
            .ok_or_else(invalid)?;
        loader::open_directory(root).map_err(|_| invalid())?;
        let (bytes, inventory) =
            loader::read_input(&root.join("cm-runtime-files.json"), 4 * 1024 * 1024)
                .map_err(|_| invalid())?;
        let record: Inventory = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if inventory.sha256() != host.inventory_sha256
            || record.files.len() > 4096
            || record.files.iter().any(|entry| !relative(&entry.path))
        {
            return Err(invalid());
        }
        let paths: Vec<_> = std::iter::once(root.to_path_buf())
            .chain(record.files.iter().map(|entry| entry.under(root)))
            .collect();
        let members = paths
            .iter()
            .map(|path| file_identity(path))
            .collect::<Result<Vec<_>, _>>()?;
        validate_at(&host.executable, false)?;
        if loader::executable_hash(&host.executable).map_err(|_| invalid())?
            != host.executable_sha256
            || paths
                .iter()
                .map(|path| file_identity(path))
                .collect::<Result<Vec<_>, _>>()?
                != members
        {
            return Err(invalid());
        }
        inventory.revalidate().map_err(|_| invalid())?;
        let (bytes, _) = loader::read_input(&root.join("cm-host.json"), 4 * 1024 * 1024)
            .map_err(|_| invalid())?;
        let record: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        let release_id = record["host_release_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128)
            .ok_or_else(invalid)?
            .to_owned();
        let identity = crate::runtime_plan::HostIdentity::from_record(
            &record,
            host.executable_sha256.clone(),
        )?;
        Ok(Self {
            host: host.clone(),
            inventory,
            members,
            identity,
            release_id,
        })
    }

    pub(crate) fn revalidate(&self) -> Result<(), LoadError> {
        self.inventory
            .revalidate()
            .map_err(|_| LoadError::input("input_drift", "", "Host inventory identity changed"))?;
        if Self::capture(&self.host)?.members != self.members {
            return Err(LoadError::input(
                "input_drift",
                "",
                "Host package member identity changed",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::relative;
    use super::same_build_inode;
    use super::same_development_copy;

    #[test]
    fn copied_development_cli_requires_original_bytes_and_development_metadata() {
        let root = std::env::temp_dir().join(format!("cm-package-copy-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let original = root.join("original");
        let copied = root.join("copied");
        let manifest = root.join("codex-package.json");
        fs::write(&original, b"same Host bytes").unwrap();
        fs::copy(&original, &copied).unwrap();
        assert!(!same_development_copy(&copied, &root, &original));
        let mut package = serde_json::json!({
            "version": "0.0.0", "target": crate::loader::TARGET, "entrypoint": super::ENTRYPOINT
        });
        fs::write(&manifest, serde_json::to_vec(&package).unwrap()).unwrap();
        assert!(same_development_copy(&copied, &root, &original));
        package["target"] = "unknown-target".into();
        fs::write(&manifest, serde_json::to_vec(&package).unwrap()).unwrap();
        assert!(!same_development_copy(&copied, &root, &original));
        package["target"] = crate::loader::TARGET.into();
        package["version"] = "0.3.0-p04".into();
        fs::write(&manifest, serde_json::to_vec(&package).unwrap()).unwrap();
        assert!(!same_development_copy(&copied, &root, &original));
        package["version"] = "0.0.0".into();
        fs::write(&manifest, serde_json::to_vec(&package).unwrap()).unwrap();
        fs::write(&copied, b"changed CLI").unwrap();
        assert!(!same_development_copy(&copied, &root, &original));
        fs::copy(&original, &copied).unwrap();
        fs::remove_file(&original).unwrap();
        assert!(!same_development_copy(&copied, &root, &original));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unpackaged_exception_requires_original_inode() {
        let root = std::env::temp_dir().join(format!("cm-package-inode-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let original = root.join("original");
        let linked = root.join("linked");
        let copied = root.join("copied");
        fs::write(&original, b"same Host bytes").unwrap();
        fs::hard_link(&original, &linked).unwrap();
        fs::copy(&original, &copied).unwrap();
        #[cfg(not(windows))]
        {
            assert!(same_build_inode(&original, &original));
            assert!(same_build_inode(&linked, &original));
        }
        #[cfg(windows)]
        {
            assert!(!same_build_inode(&linked, &original));
            fs::remove_file(&linked).unwrap();
            assert!(same_build_inode(&original, &original));
        }
        assert!(!same_build_inode(&copied, &original));
        assert!(!same_build_inode(&original, &root.join("missing")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inventory_paths_cannot_escape_package() {
        assert!(relative("codex-resources/bwrap"));
        for value in ["", "/bin/codex", "../codex", "bin/../codex", "bin\\codex"] {
            assert!(!relative(value));
        }
    }

    #[test]
    fn upgrade_package_member_identity_detects_same_bytes_replacement() {
        let root = std::env::temp_dir().join(crate::profile::temporary("cm-package-pin"));
        fs::create_dir(&root).unwrap();
        let path = root.join("member");
        fs::write(&path, b"same bytes").unwrap();
        let before = super::file_identity(&path).unwrap();
        fs::rename(&path, root.join("original")).unwrap();
        fs::write(&path, b"same bytes").unwrap();
        assert!(before != super::file_identity(&path).unwrap());
        fs::remove_dir_all(root).unwrap();
    }
}
