// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 工具处理协议。包装器入栈时看参数，出栈时看内层结果。
use crate::plan::{Binding, Extensions};
use crate::runtime::{Hub, Thread, Turn};
use serde::Deserialize;
use serde_json::{Value, json};

// 与锁定版本的工具注册表对应。运行期的功能门仍由 Codex 决定。
pub const BUILTINS: &[&str] = &[
    "shell",
    "shell_command",
    "exec_command",
    "write_stdin",
    "apply_patch",
    "view_image",
    "web_search",
    "update_plan",
    "request_permissions",
    "request_user_input",
    "request_user_input_async",
    "send_message_to_user_async",
    "request_plugin_install",
    "list_available_plugins_to_install",
    "tool_search",
    "list_mcp_resource_templates",
    "list_mcp_resources",
    "read_mcp_resource",
    "spawn_agent",
    "send_input",
    "resume_agent",
    "wait_agent",
    "close_agent",
    "send_message",
    "list_agents",
    "followup_task",
    "interrupt_agent",
    "wait_for_environment",
    "multi_env_copy_file",
    "exec",
    "wait",
    "sleep",
    "curr_time",
    "new_context",
    "get_context_remaining",
    "get_goal",
    "create_goal",
    "update_goal",
    "imagegen",
    "add_ad_hoc_note",
    "list",
    "read",
    "search",
    "run",
    "installations",
];
pub(crate) fn validate(ext: &Extensions) -> Result<(), String> {
    let known = |s: &str| BUILTINS.contains(&s) || ext.at("tool.add", s).next().is_some();
    for b in &ext.bindings {
        let c = &b.contribution;
        let name = b.resource();
        if b.point == "tool.add" {
            if BUILTINS.contains(&name) {
                return Err(format!(
                    "{}: tool {name} already exists, use tool.replace",
                    b.owner
                ));
            }
            if c.description.is_none()
                || c.parameters.as_ref().is_none_or(|p| {
                    p["type"] != "object" || p.get("properties").is_some_and(|v| !v.is_object())
                })
                || c.output_schema.as_ref().is_some_and(|s| !s.is_object())
            {
                return Err(format!(
                    "{}: {name} requires a description and object parameters schema, output_schema must be an object",
                    b.owner
                ));
            }
        } else if matches!(b.point, "tool.wrap" | "tool.replace" | "tool.disable") && !known(name) {
            return Err(format!("{}: unknown tool {name}", b.owner));
        }
    }
    for key in ext.disabled.keys() {
        if let Some(name) = key.strip_prefix("tools.")
            && !known(name)
        {
            return Err(format!("unknown tool {name}"));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Continue,
    Rewrite { arguments: Value },
    Replace { result: Value },
    Cancel { reason: String },
}

pub struct Call {
    _thread: Thread,
    turn: Turn,
    entered: Vec<Binding>,
    pub arguments: Value,
    pub result: Option<Value>,
}

impl Call {
    pub fn wrapped(&self) -> bool {
        !self.entered.is_empty()
    }
    /// None 表示原样保留宿主结果，包括附件、截断和成功状态。
    pub async fn finish(self, original: Value) -> Result<Option<Value>, String> {
        let mut value = self.result;
        for b in self.entered.into_iter().rev() {
            let msg = json!({"phase":"after","tool":b.resource(),"arguments":self.arguments,"result":value.as_ref().unwrap_or(&original)});
            let action = self.turn.invoke(&b, msg).await;
            if self.turn.disabled(&b.owner) {
                continue;
            }
            match action? {
                Action::Continue => {}
                Action::Replace { result } => value = Some(result),
                Action::Cancel { reason } => {
                    return Err(format!("{} cancelled {}: {reason}", b.owner, b.resource()));
                }
                Action::Rewrite { .. } => {
                    return Err(format!(
                        "{}: cannot rewrite arguments after execution",
                        b.owner
                    ));
                }
            }
        }
        Ok(value)
    }
}

impl Hub {
    pub async fn prepare_tool(&self, name: &str, arguments: Value) -> Result<Call, String> {
        let ext = self.extensions();
        if let Some(owner) = ext.disabled_by(&format!("tools.{name}")) {
            return Err(format!("{name} disabled by {owner}"));
        }
        let thread = self.thread();
        let turn = thread.turn();
        let mut call = Call {
            _thread: thread,
            turn,
            entered: vec![],
            arguments,
            result: None,
        };
        for b in ext.at("tool.wrap", name) {
            let msg = json!({"phase":"before","tool":name,"arguments":call.arguments});
            let action = call.turn.invoke(b, msg).await;
            if call.turn.disabled(&b.owner) {
                continue;
            }
            match action? {
                Action::Continue => {}
                Action::Rewrite { arguments } => call.arguments = arguments,
                Action::Replace { result } => {
                    call.result = Some(result);
                    return Ok(call);
                }
                Action::Cancel { reason } => {
                    return Err(format!("{} cancelled {name}: {reason}", b.owner));
                }
            }
            call.entered.push(b.clone());
        }
        if let Some(b) = ext.at("tool.replace", name).next() {
            call.result = Some(
                call.turn
                    .invoke(
                        b,
                        json!({"phase":"replace","tool":name,"arguments":call.arguments}),
                    )
                    .await?,
            );
        }
        Ok(call)
    }
    pub async fn add_tool(&self, b: &Binding, arguments: Value) -> Result<Value, String> {
        let thread = self.thread();
        thread
            .turn()
            .invoke(
                b,
                json!({"phase":"call","tool":b.resource(),"arguments":arguments}),
            )
            .await
    }
    pub async fn tool_parallel(&self, name: &str, upstream: bool) -> Result<bool, String> {
        let ext = self.extensions();
        let Some(b) = ext.at("tool.schedule", "tool.schedule").next() else {
            return Ok(upstream);
        };
        let thread = self.thread();
        let result: Option<bool> = thread
            .turn()
            .invoke(b, json!({"tool":name,"parallel":upstream}))
            .await?;
        Ok(result.unwrap_or(upstream))
    }
}
