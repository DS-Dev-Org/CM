// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! format 3 包的声明解析与验证。
use serde::Deserialize;
use serde::Serialize;

use crate::config::Contract;
use crate::loader;
use crate::loader::Contribution;
use crate::loader::Dependency;
use crate::loader::Manifest;
use crate::loader::Resource;
use crate::runtime_plan::HostIdentity;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ModKind {
    Sdk,
    ExactHost,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binary {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub target: String,
    pub entry: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub glibc_min: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_min: Option<String>,
    pub cpu: String,
}

impl Binary {
    pub(crate) fn valid_platform(&self) -> bool {
        let cpu = match self.target.as_str() {
            "x86_64-unknown-linux-gnu" | "x86_64-pc-windows-msvc" => "x86-64",
            "aarch64-unknown-linux-gnu" | "aarch64-pc-windows-msvc" => "armv8-a",
            _ => return false,
        };
        self.cpu == cpu
            && if self.target.ends_with("-pc-windows-msvc") {
                self.path.ends_with(".dll")
                    && self.glibc_min.is_empty()
                    && self
                        .windows_min
                        .as_deref()
                        .and_then(windows_version)
                        .is_some()
            } else {
                self.path.ends_with(".so")
                    && self.windows_min.is_none()
                    && system_version(&self.glibc_min).is_some()
            }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExactHost {
    pub build_id: String,
    pub executable_sha256: String,
    pub patch_map_sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Compatibility {
    pub abi_major: u16,
    pub abi_minor_min: u16,
    pub abi_minor_max: u16,
    pub host_api_min: String,
    pub required_capabilities: Vec<String>,
    pub exact_host: Option<ExactHost>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Provenance {
    pub repository: String,
    pub revision: String,
    pub release_notes: String,
    pub license: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub owner: String,
    pub schema: String,
    pub version: u32,
    pub preserve: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BinaryManifest {
    pub format_version: u32,
    pub id: String,
    pub version: String,
    pub kind: ModKind,
    pub binary: Binary,
    pub compat: Compatibility,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    pub contributions: Vec<Contribution>,
    #[serde(default)]
    pub resources: Vec<Resource>,
    pub config: Option<Contract>,
    pub state: Option<State>,
    pub provenance: Provenance,
    pub commands: Option<crate::commands::Metadata>,
}

pub(crate) fn parse(bytes: &[u8]) -> Result<Manifest, crate::LoadError> {
    let invalid =
        |owner: &str, message: &str| crate::LoadError::input("manifest_parse", owner, message);
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("", "manifest: invalid UTF-8"))?;
    let value: toml::Value =
        toml::from_str(text).map_err(|_| invalid("", "manifest: invalid TOML"))?;
    let owner = value
        .get("id")
        .and_then(toml::Value::as_str)
        .filter(|id| loader::identifier(id))
        .unwrap_or("")
        .to_string();
    if value
        .get("format_version")
        .and_then(toml::Value::as_integer)
        != Some(3)
    {
        return Err(invalid(&owner, "manifest: format 3 required"));
    }
    let external: BinaryManifest = value
        .try_into()
        .map_err(|_| invalid(&owner, "manifest: invalid format 3 fields"))?;
    external.validate().map_err(|e| invalid(&owner, &e))?;
    Ok(Manifest {
        format_version: 3,
        id: external.id.clone(),
        version: external.version.clone(),
        payload: external.binary.path.clone(),
        payload_size: external.binary.size,
        payload_sha256: external.binary.sha256.clone(),
        target: external.binary.target.clone(),
        abi_major: external.compat.abi_major,
        abi_minor: external.compat.abi_minor_min,
        required_capabilities: external.compat.required_capabilities.clone(),
        dependencies: external.dependencies.clone(),
        conflicts: external.conflicts.clone(),
        contributions: external.contributions.clone(),
        resources: external.resources.clone(),
        binary_manifest: Some(external),
    })
}

pub(crate) fn valid_entry_name(entry: &str) -> bool {
    let entry = entry.as_bytes();
    entry.len() <= 128
        && entry
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && entry
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

impl BinaryManifest {
    fn validate(&self) -> Result<(), String> {
        let abi = &self.compat;
        if self.format_version != 3
            || !loader::identifier(&self.id)
            || semver::Version::parse(&self.version).is_err()
        {
            return Err("identity: invalid format/id/SemVer".into());
        }
        if abi.abi_major == 0 || abi.abi_minor_min > abi.abi_minor_max {
            return Err("compat.abi_minor: invalid or unsupported ABI interval".into());
        }
        if semver::Version::parse(&abi.host_api_min).is_err() {
            return Err("compat.host_api_min: invalid Host API SemVer".into());
        }
        if !valid_entry_name(&self.binary.entry) {
            return Err("binary.entry: invalid symbol name".into());
        }
        if !self
            .binary
            .path
            .ends_with(if cfg!(windows) { ".dll" } else { ".so" })
        {
            return Err("binary.path: unsupported payload path".into());
        }
        if self.binary.target != loader::TARGET {
            return Err("binary.target: unsupported target".into());
        }
        if self.binary.cpu != loader::CPU {
            return Err("binary.cpu: unsupported CPU baseline".into());
        }
        if !self.binary.valid_platform() {
            return Err(if cfg!(windows) {
                "binary.windows_min: invalid or mixed system declaration"
            } else {
                "binary.glibc_min: invalid system declaration"
            }
            .into());
        }
        loader::payload_path(std::path::Path::new("/package"), &self.binary.path)?;
        if self.contributions.is_empty()
            || self.contributions.len() > 128
            || self.dependencies.len() > 32
            || self.conflicts.len() > 32
            || self.resources.len() > 64
        {
            return Err("manifest: collection limit".into());
        }
        for dependency in &self.dependencies {
            if !loader::identifier(&dependency.id)
                || dependency.version.is_empty()
                || dependency.version.len() > 128
                || semver::VersionReq::parse(&dependency.version).is_err()
            {
                return Err("dependencies.version: invalid ID or SemVer range".into());
            }
        }
        if abi.required_capabilities.is_empty()
            || abi.required_capabilities.len() > 8
            || abi
                .required_capabilities
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != abi.required_capabilities.len()
        {
            return Err("compat.required_capabilities: empty/duplicate/oversized".into());
        }
        match (&self.kind, &abi.exact_host) {
            (ModKind::Sdk, None) => {}
            (ModKind::ExactHost, Some(exact))
                if exact.build_id.starts_with("sha256:")
                    && loader::digest(&exact.build_id[7..])
                    && loader::digest(&exact.executable_sha256)
                    && exact
                        .patch_map_sha256
                        .as_ref()
                        .is_none_or(|s| loader::digest(s)) => {}
            _ => return Err("compat.exact_host: invalid binding for Mod kind".into()),
        }
        let p = &self.provenance;
        if !p.repository.starts_with("https://")
            || p.repository.len() > 512
            || ![40, 64].contains(&p.revision.len())
            || !p
                .revision
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            || p.license.is_empty()
            || p.license.len() > 128
            || p.release_notes.is_empty()
            || p.release_notes.len() > 2048
        {
            return Err("provenance: invalid source/revision/license/release notes".into());
        }
        if let Some(state) = &self.state
            && (state.owner != self.id || !loader::identifier(&state.schema) || state.version == 0)
        {
            return Err("state: invalid owner/schema/version".into());
        }
        if abi
            .required_capabilities
            .iter()
            .any(|cap| cap == crate::state::CAPABILITY)
            && self.state.as_ref().is_none_or(|state| {
                !crate::state::component(&state.owner) || !crate::state::component(&state.schema)
            })
        {
            return Err("state.files.v1: requires an owned state declaration".into());
        }
        if let Some(config) = &self.config {
            config.validate()?;
        }
        crate::commands::validate_manifest(self)?;
        Ok(())
    }

    pub(crate) fn compatible(&self, host: &HostIdentity) -> Result<(), String> {
        let minimum =
            semver::Version::parse(&self.compat.host_api_min).map_err(|_| "compat.host_api_min")?;
        if semver::Version::parse(&host.api_version).map_err(|_| "Host API identity")? < minimum {
            return Err("compat.host_api_min: Host API is too old".into());
        }
        if let Some(exact) = &self.compat.exact_host {
            if exact.build_id != host.build_id {
                return Err("compat.exact_host.build_id: Host build differs".into());
            }
            if exact.executable_sha256 != host.executable_sha256 {
                return Err("compat.exact_host.executable_sha256: Host executable differs".into());
            }
            if let Some(map) = &exact.patch_map_sha256
                && host.patch_map_sha256.as_ref() != Some(map)
            {
                return Err(
                    "compat.exact_host.patch_map_sha256: Host map differs or is absent".into(),
                );
            }
        }
        if !host.abis.iter().any(|value| {
            value.split_once('.').is_some_and(|(major, minor)| {
                major.parse::<u16>() == Ok(self.compat.abi_major)
                    && minor.parse::<u16>().is_ok_and(|minor| {
                        (self.compat.abi_minor_min..=self.compat.abi_minor_max).contains(&minor)
                    })
            })
        }) {
            return Err("compat.abi: Host does not advertise a matching ABI".into());
        }
        #[cfg(not(windows))]
        {
            let actual = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) }
                .to_str()
                .map_err(|_| "glibc identity")?;
            if system_version(actual) < system_version(&self.binary.glibc_min) {
                return Err("binary.glibc_min: current system is too old".into());
            }
        }
        #[cfg(windows)]
        {
            let actual = loader::windows_system_version()?;
            let actual = windows_version(&actual).ok_or("native Windows identity")?;
            let minimum = self
                .binary
                .windows_min
                .as_deref()
                .and_then(windows_version)
                .ok_or("binary.windows_min: invalid system declaration")?;
            if actual < minimum {
                return Err("binary.windows_min: current system is too old".into());
            }
        }
        Ok(())
    }

    pub(crate) fn summary(&self) -> serde_json::Value {
        let mut value = serde_json::json!({
            "kind": self.kind, "binary": self.binary, "compat": self.compat,
            "dependencies": self.dependencies, "conflicts": self.conflicts,
            "state": self.state, "provenance": self.provenance,
            "config": self.config.as_ref().map(Contract::identity),
            "qualification": {"declared": true, "verified": false,
                "unsupported": false},
        });
        if let Some(commands) = &self.commands {
            value["commands"] =
                serde_json::to_value(commands).expect("command metadata serializes");
        }
        value
    }
}

pub(crate) fn system_version(value: &str) -> Option<(u32, u32)> {
    let (major, minor) = value.split_once('.')?;
    if value.len() > 16
        || major.is_empty()
        || minor.is_empty()
        || !major
            .bytes()
            .chain(minor.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((major.parse().ok()?, minor.parse().ok()?))
}

pub(crate) fn windows_version(value: &str) -> Option<(u32, u32, u32)> {
    if value.is_empty()
        || value.len() > 32
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    let mut parts = value.split('.');
    let version = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_format_three() {
        for version in [1, 2] {
            let bytes = format!("format_version = {version}\nid = 'obsolete'");
            let error = parse(bytes.as_bytes()).unwrap_err();
            assert_eq!(error.code, "manifest_parse");
            assert_eq!(error.message, "manifest: format 3 required");
        }
    }

    #[test]
    fn exact_host_and_abi_are_checked_without_native_loading() {
        let mut host = HostIdentity {
            build_id: format!("sha256:{}", "a".repeat(64)),
            executable_sha256: "b".repeat(64),
            target: loader::TARGET.into(),
            api_version: "0.10.0".into(),
            capabilities: vec!["test.metadata".into()],
            abis: vec!["99.0".into()],
            patch_map_sha256: Some("c".repeat(64)),
        };
        let mut manifest: BinaryManifest = serde_json::from_value(serde_json::json!({
            "format_version": 3, "id": "hook-fixture", "version": "1.0.0", "kind": "exact_host",
            "binary": {"path": "payload.so", "size": 1, "sha256": "d".repeat(64),
                "target": loader::TARGET, "entry": "cm_fixture_entry", "glibc_min": "2.17", "cpu": loader::CPU},
            "compat": {"abi_major": 99, "abi_minor_min": 0, "abi_minor_max": 2, "host_api_min": "0.10.0",
                "required_capabilities": ["test.metadata"], "exact_host": {
                    "build_id": host.build_id, "executable_sha256": host.executable_sha256,
                    "patch_map_sha256": host.patch_map_sha256}},
            "contributions": [{"id": "example", "kind": "tool", "capability": "test.metadata",
                "resource": "test.metadata"}],
            "provenance": {"repository": "https://github.com/DSLZL/CM", "revision": "e".repeat(40),
                "license": "Apache-2.0", "release_notes": "binding regression"}
        }))
        .unwrap();
        #[cfg(windows)]
        {
            manifest.binary.path = "payload.dll".into();
            manifest.binary.glibc_min.clear();
            manifest.binary.windows_min = Some("10.0.26100".into());
        }
        manifest.validate().unwrap();
        manifest.compatible(&host).unwrap();
        let foreign_cpu = if cfg!(target_arch = "x86_64") {
            "armv8-a"
        } else {
            "x86-64"
        };
        for cpu in ["unsupported", foreign_cpu] {
            manifest.binary.cpu = cpu.into();
            assert!(manifest.validate().is_err(), "{cpu}");
        }
        manifest.binary.cpu = loader::CPU.into();
        for field in [
            "build",
            "executable",
            "map",
            "missing-map",
            "unsupported-abi",
        ] {
            let mut other = host.clone();
            match field {
                "build" => other.build_id = format!("sha256:{}", "0".repeat(64)),
                "executable" => other.executable_sha256 = "0".repeat(64),
                "map" => other.patch_map_sha256 = Some("0".repeat(64)),
                "missing-map" => other.patch_map_sha256 = None,
                "unsupported-abi" => other.abis.clear(),
                _ => unreachable!(),
            }
            assert!(manifest.compatible(&other).is_err(), "{field}");
        }
        host.patch_map_sha256 = None;
        assert!(manifest.compatible(&host).is_err());
        manifest
            .compat
            .exact_host
            .as_mut()
            .unwrap()
            .patch_map_sha256 = None;
        manifest.validate().unwrap();
        manifest.compatible(&host).unwrap();
        manifest.kind = ModKind::Sdk;
        manifest.compat.exact_host = None;
        manifest.validate().unwrap();
        manifest.compatible(&host).unwrap();
    }

    #[test]
    fn windows_minimum_is_explicit_and_target_bound() {
        let mut binary: Binary = serde_json::from_value(serde_json::json!({
            "path": "payload.dll", "size": 1, "sha256": "a".repeat(64),
            "target": "aarch64-pc-windows-msvc", "entry": "cm_fixture_entry",
            "windows_min": "10.0.26100", "cpu": "armv8-a"
        }))
        .unwrap();
        assert!(binary.valid_platform());
        binary.glibc_min = "2.17".into();
        assert!(!binary.valid_platform());
        binary.glibc_min.clear();
        for value in [
            "",
            "10.0",
            "10.a.26100",
            "+10.0.26100",
            "10.0.26100.1",
            "10.0.4294967296",
        ] {
            assert!(windows_version(value).is_none(), "{value}");
            binary.windows_min = Some(value.into());
            assert!(!binary.valid_platform(), "{value}");
        }
        binary.windows_min = Some("10.0.26100".into());
        binary.target = "aarch64-unknown-linux-gnu".into();
        assert!(!binary.valid_platform());
        binary.windows_min = None;
        binary.glibc_min = "2.17".into();
        binary.path = "payload.so".into();
        assert!(binary.valid_platform());
        let record = serde_json::to_value(binary).unwrap();
        assert!(record.get("windows_min").is_none());
        assert_eq!(record["glibc_min"], "2.17");
    }

    #[test]
    fn semver_prereleases_and_build_metadata_use_the_locked_library() {
        let req = semver::VersionReq::parse(">=1.2.3, <2.0.0").unwrap();
        assert!(req.matches(&semver::Version::parse("1.4.0+release").unwrap()));
        assert!(!req.matches(&semver::Version::parse("1.4.0-rc.1").unwrap()));
        assert!(
            super::parse(b"format_version = 3\npostinstall = 'secret'\n")
                .unwrap_err()
                .message
                .contains("format 3 fields")
        );
    }
}
