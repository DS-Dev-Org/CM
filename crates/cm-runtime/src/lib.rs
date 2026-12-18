// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! CM 的 Host 身份、包验证、运行计划和托管状态。
#[cfg(all(windows, target_arch = "aarch64"))]
compile_error!("CM_STORAGE_WINDOWS_ARM64_EXPECTED_COMPILE_FAILURE");

#[cfg(not(all(
    any(
        all(target_os = "linux", target_env = "gnu"),
        all(windows, target_env = "msvc"),
        target_os = "macos"
    ),
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
compile_error!("CM native runtime requires x86_64 or AArch64 on GNU Linux, MSVC Windows or macOS");

use serde::Serialize;

pub use ext::commands;
pub mod author;
pub mod config;
mod crash;
mod diagnostics;
pub mod ext;
mod fs;
pub mod host;
pub mod index;
mod loader;
mod manifest;
pub mod modules;
pub mod plan;
pub mod runtime;
mod settings;
pub mod state;
pub mod store;
mod trust;
pub mod ui;

#[cfg(feature = "fault-injection")]
pub use fs::fault::{count_package_hashes, fail_before_rename, fail_copy, fail_switch};

#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing {
    #[cfg(target_os = "linux")]
    pub fn elf(bytes: &[u8]) {
        let _ = crate::loader::dl::elf::check(bytes);
    }

    pub fn zip(bytes: &[u8]) {
        let _ = crate::loader::zip_files(bytes, crate::loader::MAX_PACKAGE);
    }

    pub fn manifest(bytes: &[u8]) {
        let _ = crate::manifest::parse(bytes);
    }

    pub fn cm_set(bytes: &[u8]) {
        if let Ok(input) = std::str::from_utf8(bytes) {
            let mut selection = crate::config::absent(vec![]);
            let opts = crate::config::Options {
                profile: None,
                overrides: vec![input.into()],
            };
            if let Ok(legacy) = selection.apply(&opts) {
                let _ = selection.resolve(&legacy, &Default::default(), false);
            }
        }
    }

    pub fn toml(bytes: &[u8]) {
        let _ = crate::config::Selection::parse(bytes);
    }
}

pub use diagnostics::{LoadRule, init_logging};
pub use host::package;
pub use loader::pack_cmod;
#[cfg(feature = "schema")]
pub use manifest::schema as manifest_schema;
pub use plan as runtime_plan;
pub use plan::lock as mod_lock;
pub(crate) use store::{mod_install, profile};
use trust as provenance;

#[derive(Clone)]
pub struct LoadError {
    pub rule: LoadRule,
    pub file: Option<Box<str>>,
    pub stage: String,
    pub already_native_executed: bool,
    pub message: String,
    pub code: String,
    pub mod_id: Option<String>,
    pub contribution: Option<String>,
    pub related_contributions: Vec<String>,
    pub resource: Option<String>,
    pub field: Option<String>,
    pub graph: Option<String>,
    pub native_status: Option<u32>,
}

impl LoadError {
    pub(crate) fn new(stage: &str, already_native_executed: bool, message: &str) -> Self {
        Self {
            rule: LoadRule::from_code(stage),
            file: None,
            stage: stage.into(),
            already_native_executed,
            message: message.into(),
            code: stage.into(),
            mod_id: None,
            contribution: None,
            related_contributions: Vec::new(),
            resource: None,
            field: None,
            graph: None,
            native_status: None,
        }
    }

    pub fn input(code: &str, owner: &str, message: &str) -> Self {
        let mut error = Self::new("preflight", false, message);
        error.code = code.into();
        error.rule = LoadRule::from_code(code);
        error.field = Some(
            message
                .split_once(':')
                .map(|(field, _)| field)
                .filter(|field| {
                    [
                        "cm_api",
                        "codex",
                        "format_version",
                        "config",
                        "compat",
                        "binary",
                        "dependencies",
                        "state",
                        "provenance",
                    ]
                    .iter()
                    .any(|prefix| field.starts_with(prefix))
                        && field
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                })
                .unwrap_or(code)
                .into(),
        );
        error.graph = if code.starts_with("dependency")
            || code == "missing_dependency"
            || code == "unsupported_version"
        {
            Some("initialization".into())
        } else if code.contains("hook")
            || code.starts_with("contribution")
            || code == "exclusive_conflict"
        {
            Some("contribution".into())
        } else {
            None
        };
        error.owner(owner, None)
    }

    pub(crate) fn owner(mut self, owner: &str, contribution: Option<&str>) -> Self {
        self.mod_id = (!owner.is_empty()).then(|| owner.to_string());
        if let Some(contribution) = contribution {
            self.contribution = Some(contribution.into());
        }
        self
    }

    pub(crate) fn at(mut self, home: &std::path::Path, path: &std::path::Path) -> Self {
        let relative = path
            .strip_prefix(home)
            .ok()
            .and_then(std::path::Path::to_str)
            .map(|path| path.replace('\\', "/"));
        self.file = relative
            .filter(|value| loader::payload_path(home, value).is_ok())
            .map(String::into_boxed_str);
        self
    }

    pub fn json(&self) -> serde_json::Value {
        diagnostics::error(self)
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let diagnostic = crate::diagnostics::error(self);
        write!(
            output,
            "CM {} [{}] mod={} file={} (already_native_executed={}): {}; next_action={}",
            diagnostic["stage"].as_str().unwrap_or("unknown"),
            diagnostic["code"].as_str().unwrap_or("unknown"),
            diagnostic["mod_id"].as_str().unwrap_or("-"),
            diagnostic["file"]
                .as_str()
                .or_else(|| diagnostic["resource"].as_str())
                .unwrap_or("-"),
            self.already_native_executed,
            diagnostic["message"]
                .as_str()
                .unwrap_or("operation rejected"),
            diagnostic["next_action"]
                .as_str()
                .unwrap_or("inspect the verified receipt")
        )
    }
}

impl std::fmt::Debug for LoadError {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, output)
    }
}

impl Serialize for LoadError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        crate::diagnostics::error(self).serialize(serializer)
    }
}

impl std::error::Error for LoadError {}
