// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 清单、加载、派发和文档共同使用的扩展点登记表。
pub mod commands;
pub mod content;
pub mod display;
pub mod input;
pub mod model_request;
pub mod security;
pub mod tools;
pub use crate::manifest::{Contribution, Kind};
use cm_abi::Event;
use semver::{Op, VersionReq};
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum ScopeLevel {
    Instance,
    Thread,
    Turn,
    Request,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum Cardinality {
    Stack,
    Exclusive,
    Chain,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum ResourceRule {
    Owned,
    Fixed,
    ToolName,
    ToolTarget,
    Cli,
    Slash,
    Command,
    Key,
    Message,
    Module,
    Service,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stability {
    Stable,
    Experimental,
}

#[derive(Clone, Copy, Debug)]
pub struct ExtPoint {
    pub id: &'static str,
    pub capability: &'static str,
    pub kinds: &'static [Kind],
    pub event: Event,
    pub scope: ScopeLevel,
    pub cardinality: Cardinality,
    pub resource: ResourceRule,
    pub since: (u64, u64),
    pub stability: Stability,
}

macro_rules! point {
    ($id:literal,$cap:literal,$kind:ident,$scope:ident,$count:ident,$rule:ident,$stability:ident) => {
        ExtPoint {
            id: $id,
            capability: $cap,
            kinds: &[Kind::$kind],
            event: Event::Service,
            scope: ScopeLevel::$scope,
            cardinality: Cardinality::$count,
            resource: ResourceRule::$rule,
            since: (1, 0),
            stability: Stability::$stability,
        }
    };
}

pub const POINTS: &[ExtPoint] = &[
    point!(
        "ui.theme", "ui.theme", Theme, Instance, Exclusive, Fixed, Stable
    ),
    point!(
        "ui.key", "ui.key", KeyBinding, Instance, Exclusive, Key, Stable
    ),
    ExtPoint {
        event: Event::Canvas,
        ..point!(
            "ui.slot.statusbar.right",
            "ui.slot.statusbar.right",
            StatusbarRight,
            Instance,
            Exclusive,
            Fixed,
            Stable
        )
    },
    ExtPoint {
        event: Event::Canvas,
        ..point!(
            "ui.statusbar.replace",
            "ui.statusbar.replace",
            StatusbarReplace,
            Instance,
            Exclusive,
            Fixed,
            Stable
        )
    },
    point!(
        "command.cli.add",
        "cli.command.v1",
        CliCommand,
        Instance,
        Exclusive,
        Cli,
        Stable
    ),
    point!(
        "command.slash.add",
        "tui.command.v1",
        TuiCommand,
        Instance,
        Exclusive,
        Slash,
        Stable
    ),
    point!(
        "command.hide",
        "command.edit",
        CommandHide,
        Instance,
        Stack,
        Command,
        Stable
    ),
    point!(
        "command.alias",
        "command.edit",
        CommandAlias,
        Instance,
        Stack,
        Command,
        Stable
    ),
    point!(
        "command.rename",
        "command.edit",
        CommandRename,
        Instance,
        Exclusive,
        Command,
        Stable
    ),
    point!(
        "command.before",
        "command.edit",
        CommandBefore,
        Request,
        Stack,
        Command,
        Stable
    ),
    point!(
        "command.after",
        "command.edit",
        CommandAfter,
        Request,
        Stack,
        Command,
        Stable
    ),
    point!(
        "command.replace",
        "command.edit",
        CommandReplace,
        Request,
        Exclusive,
        Command,
        Stable
    ),
    point!(
        "tool.add",
        "runtime.tool.v1",
        Tool,
        Request,
        Exclusive,
        ToolName,
        Stable
    ),
    point!(
        "tool.disable",
        "tool.edit",
        ToolDisable,
        Instance,
        Stack,
        ToolTarget,
        Stable
    ),
    point!(
        "tool.wrap",
        "tool.edit",
        ToolAround,
        Request,
        Chain,
        ToolTarget,
        Stable
    ),
    point!(
        "tool.replace",
        "tool.edit",
        ToolReplacement,
        Request,
        Exclusive,
        ToolTarget,
        Stable
    ),
    point!(
        "tool.schedule",
        "tool.schedule",
        ToolSchedule,
        Turn,
        Exclusive,
        Fixed,
        Experimental
    ),
    point!(
        "security.sandbox",
        "security.sandbox",
        SandboxMode,
        Instance,
        Exclusive,
        Fixed,
        Stable
    ),
    point!(
        "security.approval",
        "security.approval",
        ApprovalMode,
        Instance,
        Exclusive,
        Fixed,
        Stable
    ),
    point!(
        "security.auto_approve",
        "security.auto_approve",
        AutoApprove,
        Request,
        Stack,
        Fixed,
        Stable
    ),
    point!(
        "module.disable",
        "module.disable",
        ModuleDisable,
        Instance,
        Stack,
        Module,
        Stable
    ),
    point!(
        "service", "service", Service, Request, Exclusive, Service, Stable
    ),
    point!(
        "lifecycle",
        "runtime.lifecycle.v1",
        Lifecycle,
        Instance,
        Stack,
        Owned,
        Stable
    ),
    point!(
        "context.section",
        "runtime.context_section.v1",
        ContextSection,
        Turn,
        Stack,
        Owned,
        Stable
    ),
    point!(
        "input.submit",
        "input.submit",
        InputRewrite,
        Request,
        Stack,
        Fixed,
        Stable
    ),
    point!(
        "input.edit",
        "input.edit",
        InputEdit,
        Request,
        Stack,
        Key,
        Stable
    ),
    point!(
        "model.request",
        "model.request",
        ModelRequest,
        Turn,
        Stack,
        Fixed,
        Stable
    ),
    point!(
        "content.rewrite",
        "content.rewrite",
        ContentRewrite,
        Request,
        Stack,
        Message,
        Stable
    ),
    point!(
        "display.rewrite",
        "display.rewrite",
        DisplayRewrite,
        Request,
        Stack,
        Message,
        Stable
    ),
    point!(
        "response.stream",
        "core.response_stream_observe.v1",
        ResponseStream,
        Turn,
        Chain,
        Fixed,
        Experimental
    ),
    point!(
        "output.limit",
        "core.exec_output_limit.v1",
        OutputLimit,
        Request,
        Stack,
        Fixed,
        Experimental
    ),
];

pub fn capabilities() -> Vec<String> {
    POINTS
        .iter()
        .map(|p| p.capability)
        .chain(std::iter::once(crate::state::CAPABILITY))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

pub fn point(kind: &Kind) -> &'static ExtPoint {
    POINTS
        .iter()
        .find(|p| p.kinds.contains(kind))
        .expect("every contribution kind has one extension point")
}

pub(crate) fn name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= cm_abi::MAX_CONTRIBUTION_NAME_BYTES
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
}
pub fn protected(s: &str) -> bool {
    matches!(
        s,
        "cm" | "/cm" | "help" | "mod" | "self" | "cm mod" | "cm self"
    )
}

impl ExtPoint {
    pub fn check_since(&self, range: &str) -> Result<(), String> {
        let req = VersionReq::parse(range).map_err(|_| "invalid cm_api range")?;
        let floor = req
            .comparators
            .iter()
            .filter(|c| !matches!(c.op, Op::Less | Op::LessEq))
            .map(|c| (c.major, c.minor.unwrap_or(0)))
            .max()
            .unwrap_or_default();
        if floor < self.since {
            return Err(format!(
                "cm_api: {} requires raising the lower bound to {}.{}",
                self.id, self.since.0, self.since.1
            ));
        }
        Ok(())
    }

    pub(crate) fn validate(&self, owner: &str, c: &Contribution) -> Result<(), String> {
        let r = c.resource.as_str();
        crate::ui::validate(c)?;
        let valid = match self.resource {
            ResourceRule::Owned => crate::commands::valid_name(owner, r),
            ResourceRule::Fixed => r == self.id || r == self.capability,
            ResourceRule::ToolName => {
                name(r)
                    && !r.starts_with("cm__")
                    && !r.starts_with("core__")
                    && r.split_once("__")
                        .is_none_or(|(ns, suffix)| ns == owner && !suffix.is_empty())
            }
            ResourceRule::ToolTarget => name(r),
            ResourceRule::Cli => !protected(r) && name(r),
            ResourceRule::Slash => r.strip_prefix('/').is_some_and(name),
            ResourceRule::Command => !protected(r) && name(r.strip_prefix('/').unwrap_or(r)),
            ResourceRule::Key => input::valid_key(r),
            ResourceRule::Message => {
                matches!(r, "user" | "assistant" | "tool_call" | "tool_result")
            }
            ResourceRule::Module => crate::modules::can_disable(r),
            ResourceRule::Service => r
                .split_once('/')
                .is_some_and(|(id, s)| id == owner && name(s)),
        };
        if !valid {
            return Err(format!("{}: unsupported target {r}", self.id));
        }
        if c.capability != self.capability
            || c.priority != 0
            || (self.cardinality == Cardinality::Exclusive
                && (!c.order_before.is_empty() || !c.order_after.is_empty()))
        {
            return Err(format!(
                "{}: invalid capability, priority or ordering",
                self.id
            ));
        }
        let streams = matches!(c.kind, Kind::DisplayRewrite | Kind::ContentRewrite)
            && r == "assistant"
            || c.kind == Kind::ResponseStream;
        if streams != c.stream.is_some() {
            return Err(format!(
                "{}: stream must be set exactly for assistant output handlers and response observers",
                self.id
            ));
        }
        if c.description.as_ref().is_some_and(|s| {
            s.trim().is_empty() || s.len() > 4096 || s.chars().any(|c| c.is_control() && c != '\n')
        }) {
            return Err("description: invalid or empty".into());
        }
        if c.kind != Kind::Tool && (c.parameters.is_some() || c.output_schema.is_some()) {
            return Err("schema: only new tools accept schemas".into());
        }
        if matches!(c.kind, Kind::CommandAlias | Kind::CommandRename) {
            let alias = c.name.as_deref().ok_or("commands: expected name")?;
            if !name(alias) || protected(alias) {
                return Err("commands: invalid or protected name".into());
            }
        } else if c.kind == Kind::KeyBinding {
            if c.name
                .as_deref()
                .is_none_or(|id| !crate::loader::identifier(id))
            {
                return Err("ui.key requires a target mod name".into());
            }
        } else if c.name.is_some() {
            return Err("name: expected alias or rename".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn points_have_unique_kinds_and_enforce_the_declared_floor() {
        let mut keys = std::collections::BTreeSet::new();
        let mut kinds = std::collections::BTreeSet::new();
        for p in POINTS {
            assert!(keys.insert(p.id));
            for k in p.kinds {
                assert!(kinds.insert(k));
            }
        }
        let future = ExtPoint {
            since: (1, 3),
            ..POINTS[0]
        };
        for range in ["^1.0", "*", "<2.0", ">=1.2, <2"] {
            assert!(future.check_since(range).unwrap_err().contains("1.3"));
        }
        for range in ["^1.3", ">=1.3, <2", "~1.4"] {
            future.check_since(range).unwrap();
        }
    }
}
