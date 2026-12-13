// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 模式在启动时选择一次。命令审批使用当次请求的扩展快照。
use crate::runtime::{Hub, Turn};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sandbox {
    pub mode: SandboxMode,
    #[serde(default)]
    pub writable_roots: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalMode {
    Untrusted,
    OnRequest,
    Never,
}

#[derive(Debug)]
pub struct Setting<T> {
    pub owner: String,
    pub value: T,
}

#[derive(Default, Debug)]
pub struct Settings {
    pub sandbox: Option<Setting<Sandbox>>,
    pub approval: Option<Setting<ApprovalMode>>,
    pub rules: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Approve,
    Abstain,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Approval {
    pub owner: String,
    pub rule: String,
}

impl SandboxMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }
}

impl ApprovalMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::OnRequest => "on-request",
            Self::Never => "never",
        }
    }
}

impl Settings {
    pub fn summary(&self) -> Option<String> {
        let mut changes = Vec::new();
        if let Some(s) = &self.sandbox {
            changes.push(format!(
                "{} set sandbox to {}",
                s.owner,
                s.value.mode.label()
            ));
        }
        if let Some(s) = &self.approval {
            changes.push(format!("{} set approval to {}", s.owner, s.value.label()));
        }
        changes.extend(
            self.rules
                .iter()
                .map(|id| format!("auto-approval rule {id}")),
        );
        (!changes.is_empty()).then(|| format!("CM security: {}", changes.join(", ")))
    }
}

pub fn installation_notice(owner: &str, declarations: &[super::Contribution]) -> Option<String> {
    declarations
        .iter()
        .any(|c| {
            matches!(
                c.kind,
                super::Kind::SandboxMode | super::Kind::ApprovalMode | super::Kind::AutoApprove
            )
        })
        .then(|| format!("CM: {owner} declares changes to sandbox or approval settings."))
}

impl Turn {
    async fn setting<T: serde::de::DeserializeOwned>(
        &self,
        point: &str,
        input: &Value,
    ) -> Option<Setting<T>> {
        let binding = self.extensions().at(point, point).next()?;
        match self.invoke::<Option<T>>(binding, input.clone()).await {
            Ok(value) => value.map(|value| Setting {
                owner: binding.owner.clone(),
                value,
            }),
            Err(error) => {
                eprintln!("CM: {error}. Keeping the configured mode.");
                None
            }
        }
    }
}

impl Hub {
    pub async fn security_settings(&self, cwd: &Path) -> Settings {
        let thread = self.thread();
        let turn = thread.turn();
        let input = json!({"cwd": cwd.to_string_lossy()});
        let sandbox = turn
            .setting::<Sandbox>("security.sandbox", &input)
            .await
            .filter(|s| {
                let valid = s.value.writable_roots.is_empty()
                    || (s.value.mode == SandboxMode::WorkspaceWrite
                        && s.value.writable_roots.iter().all(|p| p.is_absolute()));
                if !valid {
                    eprintln!(
                        "CM: {} provided invalid writable roots. Keeping the configured sandbox.",
                        s.owner
                    );
                }
                valid
            });
        Settings {
            sandbox,
            approval: turn.setting("security.approval", &input).await,
            rules: turn
                .extensions()
                .at("security.auto_approve", "security.auto_approve")
                .map(|b| b.key())
                .collect(),
        }
    }

    /// 只向匹配的规则发送本次请求。无效响应和超时都不能构成同意。
    pub async fn auto_approve(&self, command: &[String], cwd: &str) -> Option<Approval> {
        let thread = self.thread();
        let turn = thread.turn();
        for b in turn
            .extensions()
            .at("security.auto_approve", "security.auto_approve")
        {
            match turn
                .invoke::<Decision>(b, json!({"command":command, "cwd":cwd}))
                .await
            {
                Ok(Decision::Approve) => {
                    return Some(Approval {
                        owner: b.owner.clone(),
                        rule: b.contribution.id.clone(),
                    });
                }
                Ok(Decision::Abstain) => (),
                Err(error) => eprintln!("CM: {error}. Rule ignored."),
            }
        }
        None
    }
}

/// 一个目录可能来自工作区、显式授权或 mod。比较时也检查现有祖先的真实路径。
pub struct ProtectedPaths {
    roots: Vec<PathBuf>,
}

fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(real) => return Ok(real.join(path.strip_prefix(ancestor).expect("ancestor"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("cannot resolve sandbox path"))
}

impl ProtectedPaths {
    pub fn new(home: &Path, executable: &Path) -> std::io::Result<Self> {
        let bin = executable
            .parent()
            .ok_or_else(|| std::io::Error::other("missing CM binary directory"))?;
        let mods = home.join("mods");
        let mut roots = Vec::new();
        for dir in [home, mods.as_path(), bin] {
            let absolute = resolved(dir)?;
            if !roots
                .iter()
                .any(|root: &PathBuf| absolute.starts_with(root))
            {
                roots.push(absolute);
            }
        }
        Ok(Self { roots })
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn contains(&self, path: &Path) -> std::io::Result<bool> {
        let absolute = resolved(path)?;
        Ok(self.roots.iter().any(|root| absolute.starts_with(root)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writable_roots_cannot_include_runtime_files() {
        let root = cm_test_support::TempHome::new().unwrap();
        let base = root.path();
        let home = base.join("cm");
        let bin = base.join("bin");
        std::fs::create_dir_all(home.join("mods")).unwrap();
        std::fs::create_dir(&bin).unwrap();
        let protected = ProtectedPaths::new(&home, &bin.join("cm")).unwrap();
        let mut writes = vec![
            home.clone(),
            home.join("mods"),
            home.join("mods/new"),
            bin.clone(),
            bin.join("nested"),
            base.join("cm-project"),
            base.to_owned(),
        ];
        writes.retain(|p| !protected.contains(p).unwrap());
        assert_eq!(writes, [base.join("cm-project"), base.to_owned()]);
        assert_eq!(
            protected.roots(),
            [home.canonicalize().unwrap(), bin.canonicalize().unwrap()]
        );
    }
}
