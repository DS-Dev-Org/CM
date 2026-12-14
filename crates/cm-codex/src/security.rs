// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 在启动阶段读取扩展。配置和界面只查询已解析的模式。
use cm_cli::runtime::ext::security::{ApprovalMode, SandboxMode, Settings};
use cm_cli::runtime::runtime::Hub;
use codex_protocol::approvals::ExecApprovalRequestEvent;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::{AskForApproval, ReviewDecision, WarningEvent};
use std::path::Path;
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
    if crate::commands::safe_mode() {
        text.push_str("  |  Safe mode");
    }
    if let Some(hub) = crate::commands::hub() {
        let status = hub.lifecycle_status();
        if !status.is_empty() {
            text.push_str(&format!("  |  {status}"));
        }
    }
    (text, sandbox == "danger-full-access")
}

pub fn approval(configured: AskForApproval) -> AskForApproval {
    SETTINGS
        .get()
        .and_then(|s| s.approval.as_ref())
        .map_or(configured, |setting| approval_mode(setting.value))
}

/// 只记录归属与关联编号，不复制命令文本、环境或执行结果。
pub async fn auto_approve(request: &ExecApprovalRequestEvent) -> Option<WarningEvent> {
    let hub = crate::commands::hub()?;
    // 网络访问、补充权限及必须由人确认的请求不能借普通命令的规则获得批准。
    if !request.starts_command()
        || request.additional_permissions.is_some()
        || !request
            .effective_available_decisions()
            .contains(&ReviewDecision::Approved)
    {
        return None;
    }
    let audit = hub
        .auto_approve(&request.command, &request.cwd.to_string())
        .await?;
    let data = serde_json::json!({
        "call_id": request.call_id,
        "mod_id": audit.owner,
        "rule": audit.rule,
        "turn_id": request.turn_id,
    });
    Some(WarningEvent {
        message: format!("CM auto-approval {data}"),
    })
}
