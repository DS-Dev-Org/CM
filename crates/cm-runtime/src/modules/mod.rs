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
    pub id: &'static str,
    pub operations: &'static [&'static str],
    pub timing: Timing,
}
pub const MODULES: &[Module] = &[
    Module {
        id: "commands",
        operations: &["disable", "replace", "wrap"],
        timing: Timing::Immediate,
    },
    Module {
        id: "tools",
        operations: &["disable", "replace", "wrap"],
        timing: Timing::Immediate,
    },
    Module {
        id: "tool.schedule",
        operations: &["replace"],
        timing: Timing::Immediate,
    },
    Module {
        id: "updates",
        operations: &["disable"],
        timing: Timing::Restart,
    },
    Module {
        id: "banner",
        operations: &["disable"],
        timing: Timing::Restart,
    },
    Module {
        id: "telemetry",
        operations: &["disable"],
        timing: Timing::Restart,
    },
];

pub fn can_disable(id: &str) -> bool {
    let (module, target) = id.split_once('.').unwrap_or((id, ""));
    match module {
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
