// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Public diagnostics are a projection, never a second canonical plan or a log export.
use serde_json::{Value, json};

use crate::LoadError;

/// 启用 CM 的 stderr 日志。宿主可预先安装自己的 subscriber。
pub fn init_logging() -> Result<(), LoadError> {
    let Some(raw) = std::env::var_os("CM_LOG") else {
        return Ok(());
    };
    let level = raw
        .to_str()
        .and_then(|value| value.parse::<tracing::level_filters::LevelFilter>().ok())
        .ok_or_else(|| {
            LoadError::input(
                "CM_LOG",
                "",
                "CM_LOG requires off, error, warn, info, debug or trace",
            )
        })?;
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stderr)
        .try_init();
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadRule {
    Manifest,
    Compatibility,
    Package,
    Native,
    Registration,
    PrivateDirectory,
    Environment,
    Other,
}

impl LoadRule {
    pub(crate) fn from_code(code: &str) -> Self {
        match code {
            "manifest_parse" | "setting" | "configuration" => Self::Manifest,
            "abi" | "compatibility" | "unknown_capability" => Self::Compatibility,
            "installation" | "package_write" | "package_input" | "package" => Self::Package,
            "missing_hook"
            | "hook_reference"
            | "dependency_cycle"
            | "hook_cycle"
            | "missing_dependency"
            | "dependency_version"
            | "dependency"
            | "reserved_name"
            | "runtime_name_collision"
            | "duplicate_contribution"
            | "contribution_contract"
            | "exclusive_conflict"
            | "declared_conflict" => Self::Compatibility,
            "native_load" | "on_load" => Self::Native,
            "registration" => Self::Registration,
            "private_directory" => Self::PrivateDirectory,
            _ => Self::Other,
        }
    }
}

fn public_message(error: &LoadError) -> String {
    if error.rule == LoadRule::Other {
        return "CM operation rejected; raw error text is omitted from public diagnostics.".into();
    }
    let message = error.message.as_str();
    let lower = message.to_ascii_lowercase();
    if [
        "secret",
        "password",
        "token",
        "api_key",
        "api-key",
        "authorization",
        "://",
        ":\\",
        " /",
        "\"/",
        "'/",
        "=/",
    ]
    .iter()
    .any(|name| lower.contains(name))
        || message.starts_with('/')
        || message.contains('\\')
    {
        return format!(
            "{}: <redacted>",
            identifier(error.field.as_deref().unwrap_or(&error.code))
        );
    }
    message
        .chars()
        .filter(|ch| !ch.is_control())
        .take(2048)
        .collect()
}

fn identifier(value: &str) -> &str {
    if !value.is_empty()
        && value.len() <= 160
        && value.split("::").all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
    {
        value
    } else {
        "<redacted>"
    }
}

fn optional(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(identifier)
}

fn compatibility_dimension(error: &LoadError) -> &'static str {
    let field = error.field.as_deref().unwrap_or("");
    if field.starts_with("compat.exact_host") || field == "compat.prepared_slot" {
        "exact_host"
    } else if field.starts_with("compat.abi")
        || matches!(field, "cm_api" | "binary.entry")
        || error.code == "abi"
    {
        "abi"
    } else if field == "compat.host_api_min" {
        "host_api"
    } else if field == "binary.target" || field == "binary.cpu" || error.code == "target" {
        "target_cpu"
    } else if matches!(field, "binary.glibc_min" | "binary.windows_min") {
        "system"
    } else if field == "binary.native" || error.code == "installation" {
        "native_package"
    } else if error.code.starts_with("state") {
        "state"
    } else if error.code == "unknown_capability" {
        "capability"
    } else if error.code.starts_with("contribution") || error.code == "hook_unsupported" {
        "protocol_resource"
    } else if error.graph.is_some()
        || matches!(error.code.as_str(), "conflict" | "declared_conflict")
    {
        "selection_graph"
    } else {
        "input"
    }
}

pub(crate) fn error(error: &LoadError) -> Value {
    let related_contributions: Vec<_> = error
        .related_contributions
        .iter()
        .take(128)
        .map(|value| identifier(value))
        .collect();
    let (expected, next) = match error.code.as_str() {
        "index_offline_missing" => (
            "the complete cached signed snapshot and every selected archive and proof",
            "Restore the exact missing cached inputs or fetch and review them online, then preview again.",
        ),
        "index_source" | "index_http" | "index_redirect" | "index_timeout" | "index_size" => (
            "an explicit bounded file source or the original HTTP(S) origin",
            "Check the source, certificate and transfer limits. Cross-origin redirects and credentials are unsupported.",
        ),
        "index_plan" => (
            "a new independent absolute plan file in an owned private directory",
            "Choose an unused plan path outside the Host, managed store/state/index and official profile, then preview again.",
        ),
        "index_qualification" => (
            "a valid signed qualification bound to the exact record and tested conditions",
            "Obtain intact qualification evidence. An origin signature alone cannot grant platform verification.",
        ),
        code if code.starts_with("index_") => (
            "an intact first-party signed record with unchanged release identity and matching precompiled bytes",
            "Review the record and exact archive/proof hashes; obtain corrected official inputs and preview again.",
        ),
        "hook_unsupported" => (
            "the exact Host's registered ABI-2 prepared eligibility policy slot",
            "Use a prepared-slot Mod matching cm-host-identity. Detour, layout, inline, async and signature hooks are unsupported.",
        ),
        "backend" => (
            "local Embedded execution",
            "Use this Host's local cm launch; remote backends are unsupported.",
        ),
        "mod_lock" | "input_drift" => (
            "unchanged inputs matching the selected generation and lock",
            "Restore the intended inputs; refresh the lock explicitly only after review.",
        ),
        "upgrade_source_lock" => (
            "the original configuration profile and overrides reproducing the source lock",
            "Use the source profile's original --cm-profile and --cm-set options; do not rewrite its lock.",
        ),
        "upgrade_destination" => (
            "a new independent private candidate directory",
            "Choose an empty destination outside both Host packages, the source and the official profile.",
        ),
        code if code.starts_with("state") => (
            "compatible owned state and an available runtime lease",
            "Stop this home's runtimes and inspect state/checkpoints before an explicit retry.",
        ),
        code if code.starts_with("dependency") || code == "missing_dependency" => (
            "a complete compatible dependency graph",
            "Install compatible precompiled dependencies or disable the conflicting selection.",
        ),
        _ if error.already_native_executed => (
            "a compatible native module completing the negotiated ABI operation",
            "Stop the failed runtime; inspect the Mod's verified author receipt and initialization stage.",
        ),
        _ => (
            "an intact precompiled package compatible with this Host, ABI and capabilities",
            "Run cm-host-identity and cm doctor; compare the package and verified CI receipt.",
        ),
    };
    json!({
        "stage": identifier(&error.stage), "code": identifier(&error.code),
        "rule": error.rule, "file": error.file,
        "compatibility_dimension": compatibility_dimension(error),
        "already_native_executed": error.already_native_executed,
        "mod_id": optional(&error.mod_id), "contribution": optional(&error.contribution),
        "related_contributions": related_contributions,
        "resource": optional(&error.resource), "field": optional(&error.field),
        "graph": optional(&error.graph),
        "native_status": error.native_status,
        "message": public_message(error),
        "reason": if error.already_native_executed { "native_failure" } else { "input_rejected" },
        "expected": expected,
        "actual": {"stage": identifier(&error.stage), "code": identifier(&error.code),
            "native_executed": error.already_native_executed},
        "next_action": next,
        "origin": {"verified": false, "ci_url": null,
            "next_action": "Verify the exact worker run, artifact digest and receipt; manifest URLs are declarations."}
    })
}

fn redact_provenance(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if key == "provenance" {
                    let digest = crate::loader::hash(value.to_string().as_bytes());
                    *value = json!({"declared": true, "verified": false,
                        "declaration_sha256": digest, "free_text": "<redacted>"});
                } else {
                    redact_provenance(value);
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(redact_provenance),
        _ => {}
    }
}

pub(crate) fn metadata(mut value: Value) -> Value {
    value["schema_version"] = json!(2);
    // Hashes above this boundary still identify the original immutable plan/lock.
    if let Some(mut plan) = value
        .as_object_mut()
        .and_then(|fields| fields.remove("plan"))
    {
        redact_provenance(&mut plan);
        value["plan_projection"] = plan;
        value["projection"] = json!({"canonical": false, "redacted": ["provenance"],
            "identity_fields": ["plan_sha256", "lock_sha256"]});
    } else {
        redact_provenance(&mut value);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_error_names_the_file_and_rule_without_exporting_home_or_credentials() {
        let home = std::env::temp_dir().join("cm-diagnostic-home");
        let path = home.join("mods").join("demo.cmod");
        let mut failure = LoadError::input(
            "compatibility",
            "demo",
            "binary.glibc_min: mod requires 2.41, host provides 2.28",
        )
        .at(&home, &path);
        let text = failure.to_string();
        let record = failure.json();
        assert!(text.contains("mods/demo.cmod") && text.contains("2.41") && text.contains("2.28"));
        assert_eq!(record["file"], "mods/demo.cmod");
        assert_eq!(record["rule"], "compatibility");
        assert_eq!(record["field"], "binary.glibc_min");
        assert!(!record.to_string().contains("cm-diagnostic-home"));
        failure.message = "settings: api_key=fixture-private".into();
        assert!(!failure.json().to_string().contains("fixture-private"));
        assert!(!failure.to_string().contains("fixture-private"));
        for message in [
            "load /tmp/private/input",
            "load \\server\\private",
            "load \"/opt/private\"",
        ] {
            failure.message = message.into();
            assert!(!failure.json().to_string().contains("private"));
        }
    }

    #[test]
    fn compatibility_dimensions_use_structured_context() {
        for (code, field, expected) in [
            ("manifest_parse", "compat.exact_host.build_id", "exact_host"),
            ("manifest_parse", "compat.abi_minor", "abi"),
            ("manifest_parse", "binary.entry", "abi"),
            ("host_api", "compat.host_api_min", "host_api"),
            ("manifest_parse", "binary.cpu", "target_cpu"),
            ("manifest_parse", "binary.glibc_min", "system"),
            ("package_input", "binary.native", "native_package"),
            ("state_compatibility", "state", "state"),
            ("unknown_capability", "manifest", "capability"),
            ("contribution_contract", "manifest", "protocol_resource"),
            ("declared_conflict", "manifest", "selection_graph"),
        ] {
            let mut failure = LoadError::input(code, "example-tool", "untrusted text");
            failure.field = Some(field.into());
            assert_eq!(error(&failure)["compatibility_dimension"], expected);
        }
    }

    #[test]
    fn public_errors_omit_untrusted_text_and_control_sequences() {
        let secret = "CM_DIAGNOSTIC_TEST_SECRET";
        let mut failure = LoadError::input("manifest_contract", "example-tool", secret);
        failure.resource = Some(format!("https://user:{secret}@invalid/\u{1b}[2J"));
        failure.already_native_executed = true;
        failure.contribution = Some("example-tool::greet".into());
        failure.related_contributions = vec![
            "example-tool::greet".into(),
            format!("https://user:{secret}@invalid/"),
        ];
        let diagnostic = serde_json::to_value(&failure).unwrap();
        assert!(!diagnostic.to_string().contains(secret));
        assert!(!format!("{failure:?} {failure}").contains(secret));
        assert_eq!(diagnostic["code"], "manifest_contract");
        assert_eq!(diagnostic["mod_id"], "example-tool");
        assert_eq!(diagnostic["already_native_executed"], true);
        assert_eq!(diagnostic["reason"], "native_failure");
        assert_eq!(diagnostic["contribution"], "example-tool::greet");
        assert_eq!(
            diagnostic["related_contributions"],
            json!(["example-tool::greet", "<redacted>"])
        );
        assert_eq!(diagnostic["origin"]["verified"], false);
        assert!(
            diagnostic["next_action"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }

    #[test]
    fn index_failures_explain_recovery_without_exporting_source_credentials() {
        let failure = LoadError::input(
            "index_http",
            "sdk-a",
            "https://user:secret@invalid/catalog.json",
        );
        let value = error(&failure);
        assert_eq!(value["code"], "index_http");
        assert_eq!(value["mod_id"], "sdk-a");
        assert_eq!(value["already_native_executed"], false);
        assert!(!value.to_string().contains("secret"));
        assert!(
            value["next_action"]
                .as_str()
                .unwrap()
                .contains("certificate")
        );
        let offline = error(&LoadError::input(
            "index_offline_missing",
            "sdk-a",
            "missing",
        ));
        assert!(
            offline["next_action"]
                .as_str()
                .unwrap()
                .contains("missing cached inputs")
        );
    }

    #[test]
    fn metadata_projection_preserves_canonical_identity_without_exporting_provenance() {
        let original = json!({"mods":{"example-tool":{"metadata":{"provenance":{
            "repository":"https://user:secret@invalid", "release_notes":"secret\u{1b}[2J"}}}}});
        let before = original.to_string();
        let value = metadata(
            json!({"plan": original.clone(), "plan_sha256":"canonical-hash",
            "lock_sha256":"canonical-lock", "qualification":{"verified":false}}),
        );
        assert_eq!(original.to_string(), before);
        assert!(value.get("plan").is_none());
        assert!(!value.to_string().contains("secret"));
        assert_eq!(value["plan_sha256"], "canonical-hash");
        assert_eq!(value["lock_sha256"], "canonical-lock");
        assert_eq!(value["projection"]["canonical"], false);
        assert_eq!(value["qualification"]["verified"], false);
    }
}
