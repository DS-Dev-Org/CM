// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

pub mod package;

use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::{LoadError, loader};

static HOST: OnceLock<HostIdentity> = OnceLock::new();

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HostIdentity {
    pub build_id: String,
    pub executable_sha256: String,
    pub target: String,
    pub api_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_version: Option<String>,
    pub capabilities: Vec<String>,
    pub abis: Vec<String>,
    pub patch_map_sha256: Option<String>,
}

impl HostIdentity {
    pub fn from_record(
        value: &serde_json::Value,
        executable_sha256: String,
    ) -> Result<Self, LoadError> {
        let field = |name: &str| -> Result<String, LoadError> {
            value[name]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| LoadError::input("host_identity", "", name))
        };
        let mut capabilities: Vec<String> =
            serde_json::from_value(value["capabilities"].clone())
                .map_err(|error| LoadError::input("host_identity", "", &error.to_string()))?;
        capabilities.sort();
        let abis: Vec<String> = serde_json::from_value(value["abis"].clone())
            .map_err(|error| LoadError::input("host_identity", "", &error.to_string()))?;
        let codex_version = match value.get("codex_version") {
            None => None,
            Some(version) => Some(
                version
                    .as_str()
                    .filter(|version| semver::Version::parse(version).is_ok())
                    .ok_or_else(|| LoadError::input("host_identity", "", "invalid Codex version"))?
                    .to_owned(),
            ),
        };
        let map = &value["patch_map"];
        let patch_map_sha256 = match (map.is_null(), value["patch_map_sha256"].as_str()) {
            (true, None) if value["patch_map_sha256"].is_null() => None,
            (false, Some(sha)) if loader::hash(&crate::config::json_bytes(map)) == sha => {
                Some(sha.to_owned())
            }
            _ => {
                return Err(LoadError::input(
                    "host_identity",
                    "",
                    "invalid patch map digest",
                ));
            }
        };
        Ok(Self {
            build_id: field("host_build_id")?,
            executable_sha256,
            target: loader::TARGET.into(),
            api_version: field("host_api_version")?,
            codex_version,
            capabilities,
            abis,
            patch_map_sha256,
        })
    }

    pub fn for_executable(value: &serde_json::Value, executable: &Path) -> Result<Self, LoadError> {
        let digest = loader::executable_hash(executable)
            .map_err(|error| LoadError::input("host_identity", "", &error))?;
        Self::from_record(value, digest)
    }

    pub(crate) fn read(executable: &Path) -> Result<Self, LoadError> {
        let identity = current()?;
        let digest = loader::executable_hash(executable)
            .map_err(|error| LoadError::input("host_identity", "", &error))?;
        if digest != identity.executable_sha256 {
            return Err(LoadError::input(
                "host_identity",
                "",
                "executable digest differs from the bound Host identity",
            ));
        }
        Ok(identity.clone())
    }
}

/// 将调用方验证的身份绑定到当前进程。重试同一身份时保持幂等。
pub fn bind(identity: HostIdentity) -> Result<(), LoadError> {
    if let Err(candidate) = HOST.set(identity)
        && HOST.get() != Some(&candidate)
    {
        return Err(LoadError::input(
            "host_identity",
            "",
            "conflicting Host identity",
        ));
    }
    Ok(())
}

/// 发布包使用现有清单校验。原始 Cargo 输出绑定到自身的可执行文件摘要。
pub fn bind_launch(api_version: &str, codex_version: &str) -> Result<(), LoadError> {
    if HOST.get().is_some() {
        return Ok(());
    }
    let executable = loader::current_executable()
        .map_err(|error| LoadError::input("host_identity", "", &error.to_string()))?;
    if let Some(bin) = executable.parent()
        && bin.file_name() == Some(std::ffi::OsStr::new("bin"))
        && let Some(root) = bin.parent()
    {
        for name in ["cm-host.json", "cm-runtime-files.json"] {
            match root.join(name).symlink_metadata() {
                Ok(_) => {
                    let package = package::managed_identity()?;
                    let package = package::PackagePin::capture(&package)?;
                    package.revalidate()?;
                    let mut identity = package.identity;
                    if identity
                        .codex_version
                        .as_deref()
                        .is_some_and(|version| version != codex_version)
                    {
                        return Err(LoadError::input(
                            "host_identity",
                            "",
                            "Codex version differs from the executing Host",
                        ));
                    }
                    identity.codex_version = Some(codex_version.into());
                    return bind(identity);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(LoadError::input("host_identity", "", &error.to_string()));
                }
            }
        }
    }
    let digest = loader::executable_hash(&executable)
        .map_err(|error| LoadError::input("host_identity", "", &error))?;
    bind(HostIdentity {
        build_id: format!("sha256:{digest}"),
        executable_sha256: digest,
        target: loader::TARGET.into(),
        api_version: api_version.into(),
        codex_version: Some(codex_version.into()),
        capabilities: vec!["runtime.tool.v1".into()],
        abis: Vec::new(),
        patch_map_sha256: None,
    })
}

pub(crate) fn current() -> Result<&'static HostIdentity, LoadError> {
    HOST.get()
        .ok_or_else(|| LoadError::input("host_identity", "", "Host identity is not bound"))
}

#[cfg(test)]
pub(crate) fn bind_fixture() {
    HOST.get_or_init(|| {
        let record = cm_test_support::FixtureIdentity::record();
        let executable = loader::current_executable().unwrap();
        HostIdentity::for_executable(&record, &executable).unwrap()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use cm_test_support::FixtureIdentity;

    #[test]
    fn injected_identity_is_idempotent_and_conflicting_identity_fails() {
        bind_fixture();
        let mut other = current().unwrap().clone();
        bind(other.clone()).unwrap();
        other.build_id.push('x');
        assert!(bind(other).is_err());
        assert_eq!(
            Some(current().unwrap().build_id.as_str()),
            FixtureIdentity::record()["host_build_id"].as_str()
        );
    }

    #[test]
    fn identity_record_requires_a_build_id() {
        let mut record = FixtureIdentity::record();
        record.as_object_mut().unwrap().remove("host_build_id");
        assert!(HostIdentity::from_record(&record, "0".repeat(64)).is_err());
    }
}
