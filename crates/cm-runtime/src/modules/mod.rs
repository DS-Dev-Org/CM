// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 功能开关。没有登记的子系统不能通过配置或 mod 操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    Immediate,
    Restart,
}
pub struct Module {
    pub description: &'static str,
    pub id: &'static str,
    pub operations: &'static [&'static str],
    pub timing: Timing,
}
pub const MODULES: &[Module] = &[
    Module {
        id: "statusbar",
        description: "状态栏与底部提示",
        operations: &["disable", "replace", "add_slot"],
        timing: Timing::Immediate,
    },
    Module {
        id: "commands",
        description: "命令",
        operations: &["disable", "replace", "wrap"],
        timing: Timing::Immediate,
    },
    Module {
        id: "tools",
        description: "工具",
        operations: &["disable", "replace", "wrap"],
        timing: Timing::Immediate,
    },
    Module {
        id: "tool.schedule",
        description: "工具调度",
        operations: &["replace"],
        timing: Timing::Immediate,
    },
    Module {
        id: "model.request",
        description: "发给模型的请求（系统指令、模型与推理参数）",
        operations: &["wrap"],
        timing: Timing::Immediate,
    },
    Module {
        id: "mcp",
        description: "MCP 连接",
        operations: &[],
        timing: Timing::Restart,
    },
    Module {
        id: "login",
        description: "登录",
        operations: &[],
        timing: Timing::Restart,
    },
    Module {
        id: "sandbox",
        description: "沙箱",
        operations: &[],
        timing: Timing::Restart,
    },
    Module {
        id: "updates",
        description: "更新检查",
        operations: &["disable"],
        timing: Timing::Restart,
    },
    Module {
        id: "banner",
        description: "启动提示",
        operations: &["disable"],
        timing: Timing::Restart,
    },
    Module {
        id: "telemetry",
        description: "遥测",
        operations: &["disable"],
        timing: Timing::Restart,
    },
];

pub fn can_disable(id: &str) -> bool {
    let (module, target) = id.split_once('.').unwrap_or((id, ""));
    match module {
        "footer" => target == "hints",
        "tools" => crate::ext::name(target),
        "commands" => {
            !crate::ext::protected(target)
                && crate::ext::name(target.strip_prefix('/').unwrap_or(target))
        }
        _ => MODULES
            .iter()
            .any(|m| m.id == id && m.operations.contains(&"disable")),
    }
}
