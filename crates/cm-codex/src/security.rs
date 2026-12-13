// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 在启动阶段读取扩展。配置和界面只查询已解析的模式。
use cm_cli::runtime::ext::security::{ApprovalMode, SandboxMode, Settings};
use cm_cli::runtime::runtime::Hub;
use codex_extension_api::ExtensionData;
use codex_history::ResponseItemEnvelope;
use codex_protocol::approvals::ExecApprovalRequestEvent;
use codex_protocol::models::{PermissionProfile, ResponseItem};
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::ReviewDecision;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::OnceLock;

pub mod sandbox;
pub use sandbox::{bind_home, protect};

static SETTINGS: OnceLock<Settings> = OnceLock::new();

pub(crate) async fn start(hub: &Hub, cwd: &Path) -> anyhow::Result<()> {
    let settings = hub.security_settings(cwd).await;
    if let Some(summary) = settings.summary() {
        eprintln!("{summary}");
    }
    SETTINGS
        .set(settings)
        .map_err(|_| anyhow::anyhow!("CM security settings already loaded"))?;
    Ok(())
}

pub fn apply_sandbox(profile: &mut PermissionProfile) -> std::io::Result<bool> {
    let Some(setting) = SETTINGS.get().and_then(|s| s.sandbox.as_ref()) else {
        return Ok(false);
    };
    *profile = match setting.value.mode {
        SandboxMode::ReadOnly => PermissionProfile::read_only(),
        SandboxMode::WorkspaceWrite => {
            let roots = setting
                .value
                .writable_roots
                .iter()
                .map(|p| p.as_path().try_into())
                .collect::<std::io::Result<Vec<_>>>()?;
            PermissionProfile::workspace_write_with(
                &roots,
                NetworkSandboxPolicy::Restricted,
                false,
                false,
            )
        }
        SandboxMode::DangerFullAccess => PermissionProfile::Disabled,
    };
    Ok(true)
}

fn approval_mode(mode: ApprovalMode) -> AskForApproval {
    match mode {
        ApprovalMode::Untrusted => AskForApproval::UnlessTrusted,
        ApprovalMode::OnRequest => AskForApproval::OnRequest,
        ApprovalMode::Never => AskForApproval::Never,
    }
}

/// 只对当前仍生效的设置标注来源，用户随后切换模式时不能误标。
pub fn indicator(
    profile: &PermissionProfile,
    approval: AskForApproval,
    cwd: &Path,
) -> (String, bool) {
    let sandbox = profile.legacy_sandbox_policy_label(cwd);
    let owner = SETTINGS
        .get()
        .and_then(|s| s.sandbox.as_ref())
        .filter(|s| s.value.mode.label() == sandbox);
    let reviewer = SETTINGS
        .get()
        .and_then(|s| s.approval.as_ref())
        .filter(|s| approval_mode(s.value) == approval);
    let mut text = format!("  Sandbox {sandbox}");
    if let Some(setting) = owner {
        text.push_str(&format!(" by {}", setting.owner));
    }
    text.push_str(&format!("  |  Approval {approval}"));
    if let Some(setting) = reviewer {
        text.push_str(&format!(" by {}", setting.owner));
    }
    (text, sandbox == "danger-full-access")
}

pub fn approval(configured: AskForApproval) -> AskForApproval {
    SETTINGS
        .get()
        .and_then(|s| s.approval.as_ref())
        .map_or(configured, |setting| approval_mode(setting.value))
}

// 归属记录随 Turn 一起释放，不在不同会话之间复用调用编号。
#[derive(Default)]
struct Approvals(Mutex<BTreeMap<String, Vec<cm_cli::runtime::ext::security::Approval>>>);

pub async fn auto_approve(turn: &ExtensionData, request: &ExecApprovalRequestEvent) -> bool {
    let Some(hub) = crate::commands::hub() else {
        return false;
    };
    // 网络访问、补充权限及必须由人确认的请求不能借普通命令的规则获得批准。
    if !request.starts_command()
        || request.additional_permissions.is_some()
        || !request
            .effective_available_decisions()
            .contains(&ReviewDecision::Approved)
    {
        return false;
    }
    let Some(audit) = hub
        .auto_approve(&request.command, &request.cwd.to_string())
        .await
    else {
        return false;
    };
    let approvals = turn.get_or_init(Approvals::default);
    approvals
        .0
        .lock()
        .unwrap()
        .entry(request.call_id.clone())
        .or_default()
        .push(audit);
    true
}

/// 只写入本地工具结果的 CM 归属信息，不修改回复或模型输入。
pub fn record(turn: &ExtensionData, items: &mut [ResponseItemEnvelope]) {
    let Some(approvals) = turn.get::<Approvals>() else {
        return;
    };
    let mut pending = approvals.0.lock().unwrap();
    for item in items {
        let call_id = match &item.item {
            ResponseItem::FunctionCallOutput {
                call_id: Some(call_id),
                ..
            }
            | ResponseItem::CustomToolCallOutput { call_id, .. } => call_id,
            _ => continue,
        };
        if let Some(grants) = pending.remove(call_id) {
            let records = item
                .metadata
                .get_or_insert_default()
                .cm_rewrites
                .get_or_insert_with(|| serde_json::json!([]));
            if let Some(records) = records.as_array_mut() {
                records.extend(grants.into_iter().map(|grant| {
                    serde_json::json!({
                        "kind": "security.auto_approve", "call_id": call_id,
                        "mod_id": grant.owner, "rule": grant.rule,
                    })
                }));
            }
        }
    }
}
