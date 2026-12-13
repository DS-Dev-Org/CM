// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 提交与历史共用一处写入边界。显示回调永远拿不到可写的历史对象。
mod request;
mod ui;
use crate::commands::hub;
use cm_cli::runtime::ext::content::{MessageId, Revision};
use cm_cli::runtime::runtime::Turn;
use codex_history::{ResponseItemEnvelope, RolloutItem};
use codex_protocol::models::{
    ContentItem, FunctionCallOutputBody, FunctionCallOutputContentItem, ResponseItem,
};
pub use request::prepare;
use serde::{Deserialize, Serialize};
pub use ui::{Output, complete, edit, listen, placeholder, shortcut, title_input, toggle};

#[derive(Serialize, Deserialize, Clone)]
struct Saved {
    id: MessageId,
    revision: Revision,
}

impl Saved {
    async fn rewrite(
        turn: &Turn,
        id: &MessageId,
        kind: &str,
        text: &mut String,
        tool: Option<&str>,
    ) -> Result<Self, String> {
        let revision = turn.rewrite_content(id, kind, text, tool).await?;
        if !revision.changes.is_empty() {
            text.clone_from(&revision.text);
        }
        Ok(Self {
            id: id.clone(),
            revision,
        })
    }
}

pub async fn record(
    thread: &str,
    turn_id: &str,
    user_input: bool,
    items: &mut [ResponseItemEnvelope],
) -> Result<(), String> {
    let Some(hub) = hub().filter(|h| {
        h.extensions().bindings.iter().any(|b| {
            b.active
                && matches!(
                    b.point,
                    "input.submit" | "content.rewrite" | "display.rewrite"
                )
        })
    }) else {
        return Ok(());
    };
    let owner = hub.thread();
    let turn = owner.turn();
    for entry in items {
        if entry
            .metadata
            .as_ref()
            .is_some_and(|m| m.cm_rewrites.is_some())
        {
            continue;
        }
        let id = MessageId {
            thread: thread.into(),
            turn: turn_id.into(),
            item: entry
                .item
                .id()
                .map(|v| v.as_str().to_owned())
                .unwrap_or_default(),
        };
        let mut saved = Vec::new();
        match &mut entry.item {
            ResponseItem::Message { role, content, .. }
                if role == "assistant" || (role == "user" && user_input) =>
            {
                for part in content {
                    if let ContentItem::InputText { text } | ContentItem::OutputText { text, .. } =
                        part
                    {
                        saved.push(Saved::rewrite(&turn, &id, role, text, None).await?);
                    }
                }
            }
            ResponseItem::FunctionCall {
                name, arguments, ..
            }
            | ResponseItem::CustomToolCall {
                name,
                input: arguments,
                ..
            } => {
                saved.push(Saved::rewrite(&turn, &id, "tool_call", arguments, Some(name)).await?);
            }
            ResponseItem::FunctionCallOutput { name, output, .. }
            | ResponseItem::CustomToolCallOutput { name, output, .. } => match &mut output.body {
                FunctionCallOutputBody::Text(text) => saved
                    .push(Saved::rewrite(&turn, &id, "tool_result", text, name.as_deref()).await?),
                FunctionCallOutputBody::ContentItems(parts) => {
                    for part in parts {
                        if let FunctionCallOutputContentItem::InputText { text } = part {
                            saved.push(
                                Saved::rewrite(&turn, &id, "tool_result", text, name.as_deref())
                                    .await?,
                            );
                        }
                    }
                }
            },
            _ => continue,
        }
        if saved.iter().any(|v| !v.revision.changes.is_empty()) {
            entry
                .metadata
                .get_or_insert_with(Default::default)
                .cm_rewrites = Some(serde_json::to_value(&saved).map_err(|e| e.to_string())?);
        }
        ui::remember(thread, saved, false);
    }
    Ok(())
}

pub fn restore(thread: &str, history: &[RolloutItem]) {
    for item in history {
        if let RolloutItem::ResponseItem(entry) = item
            && let Some(value) = entry.metadata.as_ref().and_then(|m| m.cm_rewrites.as_ref())
            && let Some(records) = value.as_array()
        {
            let saved: Vec<Saved> = records
                .iter()
                .filter(|r| r.get("revision").is_some())
                .filter_map(|r| serde_json::from_value(r.clone()).ok())
                .collect();
            if !saved.is_empty() {
                ui::remember(thread, saved, true);
            }
        }
    }
}
