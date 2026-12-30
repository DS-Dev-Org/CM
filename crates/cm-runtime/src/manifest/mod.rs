// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! mod.toml 的声明与验证。
use serde::Deserialize;
use serde::Serialize;

use crate::config::Contract;
use crate::loader;
use crate::runtime_plan::HostIdentity;

const LEGACY_FORMAT: u32 = 3;
pub(crate) const FORMAT: u32 = 4;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ModKind {
    Sdk,
    ExactHost,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct Binary {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub target: String,
    pub entry: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub glibc_min: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_min: Option<String>,
    pub cpu: String,
}

impl Binary {
    pub(crate) fn platform(&self) -> Option<&'static str> {
        match self.target.as_str() {
            "x86_64-unknown-linux-gnu" | "x86_64-unknown-linux-musl" => Some("linux-x64"),
            "aarch64-unknown-linux-gnu" | "aarch64-unknown-linux-musl" => Some("linux-arm64"),
            "x86_64-apple-darwin" => Some("macos-x64"),
            "aarch64-apple-darwin" => Some("macos-arm64"),
            "x86_64-pc-windows-msvc" => Some("windows-x64"),
            "aarch64-pc-windows-msvc" => Some("windows-arm64"),
            _ => None,
        }
    }

    pub(crate) fn valid_platform(&self) -> bool {
        let cpu = match self.target.as_str() {
            "x86_64-unknown-linux-gnu"
            | "x86_64-unknown-linux-musl"
            | "x86_64-pc-windows-msvc"
            | "x86_64-apple-darwin" => "x86-64",
            "aarch64-unknown-linux-gnu"
            | "aarch64-unknown-linux-musl"
            | "aarch64-pc-windows-msvc"
            | "aarch64-apple-darwin" => "armv8-a",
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
            } else if self.target.ends_with("-apple-darwin") {
                self.path.ends_with(".dylib")
                    && self.glibc_min.is_empty()
                    && self.windows_min.is_none()
            } else {
                self.path.ends_with(".so")
                    && self.windows_min.is_none()
                    && if self.target.ends_with("-linux-musl") {
                        self.glibc_min.is_empty()
                    } else {
                        system_version(&self.glibc_min).is_some()
                    }
            }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct ExactHost {
    pub build_id: String,
    pub executable_sha256: String,
    pub patch_map_sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct Provenance {
    pub repository: String,
    pub revision: String,
    pub release_notes: String,
    pub license: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub owner: String,
    pub schema: String,
    pub version: u32,
    pub preserve: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Theme,
    KeyBinding,
    StatusbarRight,
    StatusbarReplace,
    OutputLimit,
    Lifecycle,
    Tool,
    ContextSection,
    InputRewrite,
    InputEdit,
    ModelRequest,
    ContentRewrite,
    DisplayRewrite,
    ToolSchedule,
    SandboxMode,
    ApprovalMode,
    AutoApprove,
    ToolDisable,
    CommandHide,
    CommandAlias,
    CommandRename,
    CommandBefore,
    CommandAfter,
    CommandReplace,
    ModuleDisable,
    Service,
    ToolAround,
    ToolReplacement,
    ResponseStream,
    CliCommand,
    TuiCommand,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct Dependency {
    pub id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
enum Dependencies {
    Table(std::collections::BTreeMap<String, String>),
    List(Vec<Dependency>),
}

fn dependencies<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Dependency>, D::Error> {
    Ok(match Dependencies::deserialize(d)? {
        Dependencies::Table(table) => table
            .into_iter()
            .map(|(id, version)| Dependency {
                id,
                version,
                optional: false,
            })
            .collect(),
        Dependencies::List(list) => list,
    })
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Contribution {
    pub id: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub styles: std::collections::BTreeMap<String, crate::ui::Paint>,
    pub capability: String,
    pub resource: String,
    pub kind: Kind,
    #[serde(default, alias = "before")]
    pub order_before: Vec<String>,
    #[serde(default, alias = "after")]
    pub order_after: Vec<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<crate::ext::display::StreamMode>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct Resource {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reload {
    #[default]
    Automatic,
    Restart,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    #[cfg_attr(feature = "schema", schemars(extend("const" = FORMAT)))]
    pub format_version: u32,
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[a-z0-9._-]{1,128}$")))]
    pub id: String,
    pub version: String,
    pub kind: ModKind,
    /// 支持的 CM ABI SemVer 范围。
    #[cfg_attr(feature = "schema", schemars(required, length(min = 1, max = 128)))]
    pub cm_api: Option<String>,
    /// 可选的 Codex 版本范围。
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 128)))]
    pub codex: Option<String>,
    #[serde(default)]
    pub reload: Reload,
    #[serde(default)]
    pub reentrant: bool,
    pub binary: Option<Binary>,
    pub compat: Compatibility,
    #[serde(default, deserialize_with = "dependencies")]
    #[cfg_attr(feature = "schema", schemars(with = "Dependencies"))]
    pub dependencies: Vec<Dependency>,
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(max = 32)))]
    pub conflicts: Vec<String>,
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(max = 128)))]
    pub contributions: Vec<Contribution>,
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(max = 64)))]
    pub resources: Vec<Resource>,
    #[serde(default)]
    pub settings: crate::settings::Fields,
    pub config: Option<Contract>,
    pub state: Option<State>,
    pub provenance: Provenance,
    pub commands: Option<crate::commands::Metadata>,
}

pub(crate) fn parse(bytes: &[u8]) -> Result<Manifest, crate::LoadError> {
    parse_for(bytes, loader::TARGET)
}

pub(crate) fn parse_for(bytes: &[u8], target: &str) -> Result<Manifest, crate::LoadError> {
    let invalid = |owner: &str, message: &str| {
        let mut error = crate::LoadError::input("manifest_parse", owner, message);
        error.resource = Some("mod.toml".into());
        error
    };
    if bytes.len() as u64 > loader::MAX_MANIFEST {
        return Err(invalid("", "manifest: byte limit"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("", "manifest: invalid UTF-8"))?;
    let value: toml::Value =
        toml::from_str(text).map_err(|_| invalid("", "manifest: invalid TOML"))?;
    let owner = value
        .get("id")
        .and_then(toml::Value::as_str)
        .filter(|id| loader::identifier(id))
        .unwrap_or("")
        .to_string();
    let format = value
        .get("format_version")
        .and_then(toml::Value::as_integer)
        .and_then(|format| u32::try_from(format).ok());
    if !matches!(format, Some(LEGACY_FORMAT | FORMAT)) {
        return Err(invalid(&owner, "format_version: expected 3 or 4"));
    }
    for field in ["cm_api", "codex"] {
        if value.get(field).is_some_and(|range| !range.is_str()) {
            return Err(invalid(
                &owner,
                &format!("{field}: expected a SemVer range string"),
            ));
        }
    }
    if target.ends_with("-linux-musl")
        && value
            .get("binary")
            .and_then(|b| b.get("glibc_min"))
            .is_some()
    {
        return Err(invalid(
            &owner,
            &format!("binary.glibc_min: remove this field and rebuild for {target}"),
        ));
    }
    let manifest: Manifest = value
        .try_into()
        .map_err(|_| invalid(&owner, "manifest: invalid fields"))?;
    if let Some(binary) = &manifest.binary
        && binary.target != target
    {
        return Err(invalid(
            &owner,
            &format!(
                "binary.target: package requires {}, host is {target}",
                binary.target
            ),
        ));
    }
    manifest.validate().map_err(|e| invalid(&owner, &e))?;
    Ok(manifest)
}

#[cfg(feature = "schema")]
pub fn schema() -> serde_json::Value {
    let mut schema =
        serde_json::to_value(schemars::schema_for!(Manifest)).expect("清单 schema 可序列化");
    schema["$defs"]["Binary"]["properties"]["target"]["enum"] = serde_json::json!([
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "x86_64-pc-windows-msvc",
        "aarch64-pc-windows-msvc",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
    ]);
    schema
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

fn version_range(field: &str, range: &str) -> Result<semver::VersionReq, String> {
    if range.len() > 128 {
        return Err(format!("{field}: SemVer range exceeds 128 bytes"));
    }
    semver::VersionReq::parse(range).map_err(|_| format!("{field}: invalid SemVer range"))
}

impl Manifest {
    fn validate(&self) -> Result<(), String> {
        let abi = &self.compat;
        if !matches!(self.format_version, LEGACY_FORMAT | FORMAT)
            || !loader::identifier(&self.id)
            || !loader::version(&self.version)
            || semver::Version::parse(&self.version).is_err()
        {
            return Err("identity: invalid format/id/SemVer".into());
        }
        match &self.cm_api {
            Some(_) if self.format_version == LEGACY_FORMAT => {
                return Err("cm_api: requires format 4".into());
            }
            Some(range) => {
                version_range("cm_api", range)?;
            }
            None if self.format_version == FORMAT => {
                return Err("cm_api: required for format 4".into());
            }
            None => {}
        }
        if let Some(range) = &self.codex {
            version_range("codex", range)?;
        }
        if abi.abi_major == 0 || abi.abi_minor_min > abi.abi_minor_max {
            return Err("compat.abi_minor: invalid or unsupported ABI interval".into());
        }
        if semver::Version::parse(&abi.host_api_min).is_err() {
            return Err("compat.host_api_min: invalid Host API SemVer".into());
        }
        if let Some(binary) = &self.binary {
            if !valid_entry_name(&binary.entry)
                || (self.format_version == FORMAT && binary.entry != "cm_mod_entry")
            {
                return Err("binary.entry: invalid symbol name".into());
            }
            if !loader::digest(&binary.sha256) || !(1..=loader::MAX_PAYLOAD).contains(&binary.size)
            {
                return Err("binary: invalid SHA-256 or size".into());
            }
            if binary.cpu != loader::CPU {
                return Err("binary.cpu: unsupported CPU baseline".into());
            }
            if !binary.valid_platform() {
                return Err(if binary.target.ends_with("-pc-windows-msvc") {
                    "binary.windows_min: invalid or mixed system declaration"
                } else if binary.target.ends_with("-apple-darwin") {
                    "binary: macOS requires a dylib without a Linux or Windows version"
                } else {
                    "binary.glibc_min: invalid system declaration"
                }
                .into());
            }
        } else if self.format_version == LEGACY_FORMAT || self.kind == ModKind::ExactHost {
            return Err("binary: required by the format or Mod kind".into());
        }
        if self.binary.is_some() && self.contributions.is_empty() {
            return Err("contributions: a native Mod must declare its contributions".into());
        }
        if self
            .contributions
            .iter()
            .filter(|c| matches!(c.kind, Kind::StatusbarRight | Kind::StatusbarReplace))
            .count()
            > 1
        {
            return Err("canvas: one status region per native instance".into());
        }
        if self.binary.is_none()
            && self.contributions.iter().any(|c| {
                !(matches!(c.kind, Kind::Theme | Kind::KeyBinding)
                    || c.kind == Kind::ModuleDisable
                        && matches!(c.resource.as_str(), "statusbar" | "footer.hints"))
            })
        {
            return Err("contributions: a data Mod cannot declare native contributions".into());
        }
        if self.contributions.len() > 128
            || self.dependencies.len() > 32
            || self.conflicts.len() > 32
            || self.resources.len() > cm_abi::MAX_RESOURCES
        {
            return Err("manifest: collection limit".into());
        }
        let mut paths = std::collections::BTreeSet::from(["MOD.TOML".to_owned()]);
        if let Some(binary) = &self.binary {
            loader::payload_path(std::path::Path::new("/package"), &binary.path)?;
            paths.insert(binary.path.to_uppercase());
        }
        for resource in &self.resources {
            loader::payload_path(std::path::Path::new("/package"), &resource.path)?;
            if !paths.insert(resource.path.to_uppercase())
                || resource.size > loader::MAX_RESOURCE
                || !loader::digest(&resource.sha256)
            {
                return Err(
                    "resources: duplicate/overlapping path, invalid SHA-256 or size".into(),
                );
            }
        }
        let mut unique = std::collections::BTreeSet::new();
        for id in &self.conflicts {
            if !loader::identifier(id) || *id == self.id || !unique.insert(id) {
                return Err("conflicts: invalid, duplicate or self reference".into());
            }
        }
        for dependency in &self.dependencies {
            if !loader::identifier(&dependency.id)
                || dependency.id == self.id
                || !unique.insert(&dependency.id)
                || version_range("dependencies.version", &dependency.version).is_err()
            {
                return Err("dependencies.version: invalid ID or SemVer range".into());
            }
        }
        if (self.binary.is_some() && abi.required_capabilities.is_empty())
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
        crate::settings::validate(&self.settings)?;
        if self.config.is_some() && !self.settings.is_empty() {
            return Err("settings: cannot also declare a config contract".into());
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
        if let Some(range) = &self.cm_api {
            let actual =
                semver::Version::new(cm_abi::ABI_MAJOR.into(), cm_abi::ABI_MINOR.into(), 0);
            if !version_range("cm_api", range)?.matches(&actual) {
                return Err(format!(
                    "cm_api: mod requires {range}, host provides {actual}"
                ));
            }
            if u32::from(self.compat.abi_major) != cm_abi::ABI_MAJOR
                || !(u32::from(self.compat.abi_minor_min)..=u32::from(self.compat.abi_minor_max))
                    .contains(&cm_abi::ABI_MINOR)
            {
                return Err(format!(
                    "compat.abi: declared ABI interval excludes {actual}"
                ));
            }
        } else if !host.abis.iter().any(|value| {
            value.split_once('.').is_some_and(|(major, minor)| {
                major.parse::<u16>() == Ok(self.compat.abi_major)
                    && minor.parse::<u16>().is_ok_and(|minor| {
                        (self.compat.abi_minor_min..=self.compat.abi_minor_max).contains(&minor)
                    })
            })
        }) {
            return Err("compat.abi: Host does not advertise a matching ABI".into());
        }
        if let Some(range) = &self.codex {
            let actual = host.codex_version.as_deref().ok_or_else(|| {
                format!("codex: mod requires {range}, host version is unavailable")
            })?;
            let version =
                semver::Version::parse(actual).map_err(|_| "codex: invalid host version")?;
            if !version_range("codex", range)?.matches(&version) {
                return Err(format!(
                    "codex: mod requires {range}, host provides {actual}"
                ));
            }
        }
        let Some(binary) = &self.binary else {
            return Ok(());
        };
        loader::dl::check_minimum(binary)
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
        if self.format_version == FORMAT {
            value["cm_api"] = serde_json::json!(self.cm_api);
            value["codex"] = serde_json::json!(self.codex);
            value["reload"] = serde_json::json!(self.reload);
            value["reentrant"] = serde_json::json!(self.reentrant);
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
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn manifest_range_checks_match_semver_intervals(
            major in 1_u64..100,
            minor in 0_u64..100,
            actual_major in 1_u64..100,
            actual_minor in 0_u64..100,
        ) {
            let range = format!(">={major}.{minor}.0, <{}.0.0", major + 1);
            let requirement = version_range("cm_api", &range).unwrap();
            let actual = semver::Version::new(actual_major, actual_minor, 0);
            prop_assert_eq!(requirement.matches(&actual), major == actual_major && minor <= actual_minor);
        }

        #[test]
        fn malformed_manifest_diagnostics_keep_untrusted_input_out(
            bytes in prop::collection::vec(any::<u8>(), 0..512)
        ) {
            if let Err(error) = parse(&bytes) {
                prop_assert_eq!(&error.code, "manifest_parse");
                prop_assert_eq!(error.resource.as_deref(), Some("mod.toml"));
                prop_assert!(!error.message.chars().any(char::is_control));
            }
        }
    }

    #[test]
    fn rejects_obsolete_manifest_formats() {
        for version in [1, 2] {
            let bytes = format!("format_version = {version}\nid = 'obsolete'");
            let error = parse(bytes.as_bytes()).unwrap_err();
            assert_eq!(error.code, "manifest_parse");
            assert_eq!(error.message, "format_version: expected 3 or 4");
        }
    }

    #[test]
    fn exact_host_and_abi_are_checked_without_native_loading() {
        let mut host = HostIdentity {
            build_id: format!("sha256:{}", "a".repeat(64)),
            executable_sha256: "b".repeat(64),
            target: loader::TARGET.into(),
            api_version: "0.10.0".into(),
            codex_version: Some("0.175.0".into()),
            capabilities: vec!["test.metadata".into()],
            abis: vec!["99.0".into()],
            patch_map_sha256: Some("c".repeat(64)),
        };
        let mut manifest: Manifest = serde_json::from_value(serde_json::json!({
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
            let binary = manifest.binary.as_mut().unwrap();
            binary.path = "payload.dll".into();
            binary.glibc_min.clear();
            binary.windows_min = Some("10.0.26100".into());
        }
        #[cfg(target_os = "macos")]
        {
            let binary = manifest.binary.as_mut().unwrap();
            binary.path = "payload.dylib".into();
            binary.glibc_min.clear();
        }
        manifest.validate().unwrap();
        manifest.compatible(&host).unwrap();
        let foreign_cpu = if cfg!(target_arch = "x86_64") {
            "armv8-a"
        } else {
            "x86-64"
        };
        for cpu in ["unsupported", foreign_cpu] {
            manifest.binary.as_mut().unwrap().cpu = cpu.into();
            assert!(manifest.validate().is_err(), "{cpu}");
        }
        manifest.binary.as_mut().unwrap().cpu = loader::CPU.into();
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

        manifest.cm_api = Some("^1.0".into());
        assert_eq!(
            manifest.validate().unwrap_err(),
            "cm_api: requires format 4"
        );
        manifest.cm_api = None;
        manifest.format_version = FORMAT;
        manifest.binary.as_mut().unwrap().entry = "cm_mod_entry".into();
        assert_eq!(
            manifest.validate().unwrap_err(),
            "cm_api: required for format 4"
        );
        manifest.cm_api = Some("vNo".into());
        assert_eq!(
            manifest.validate().unwrap_err(),
            "cm_api: invalid SemVer range"
        );
        manifest.cm_api = Some("^2.0".into());
        manifest.validate().unwrap();
        let error = manifest.compatible(&host).unwrap_err();
        assert!(error.contains("^2.0") && error.contains("1.0.0"), "{error}");
        manifest.cm_api = Some(format!("^{}.{}", cm_abi::ABI_MAJOR, cm_abi::ABI_MINOR));
        assert!(
            manifest
                .compatible(&host)
                .unwrap_err()
                .contains("compat.abi")
        );
        manifest.compat.abi_major = cm_abi::ABI_MAJOR.try_into().unwrap();
        manifest.codex = Some("~0.174".into());
        let error = manifest.compatible(&host).unwrap_err();
        assert!(
            error.contains("~0.174") && error.contains("0.175.0"),
            "{error}"
        );
        manifest.codex = Some("~0.175".into());
        manifest.compatible(&host).unwrap();
    }

    #[test]
    fn apple_targets_require_dylibs_and_reject_other_system_minimums() {
        for (target, platform, cpu) in [
            ("x86_64-apple-darwin", "macos-x64", "x86-64"),
            ("aarch64-apple-darwin", "macos-arm64", "armv8-a"),
        ] {
            let mut binary: Binary = serde_json::from_value(serde_json::json!({
                "target":target,"path":"libexample.dylib","cpu":cpu,"size":1,"sha256":"a".repeat(64),
                "entry":"cm_mod_entry"
            })).unwrap();
            assert_eq!(binary.platform(), Some(platform));
            assert!(binary.valid_platform());
            binary.glibc_min = "2.17".into();
            assert!(!binary.valid_platform());
            binary.glibc_min.clear();
            binary.windows_min = Some("10.0.19041".into());
            assert!(!binary.valid_platform());
            binary.windows_min = None;
            binary.path = "libexample.so".into();
            assert!(!binary.valid_platform());
        }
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
                .contains("invalid fields")
        );
    }
}
