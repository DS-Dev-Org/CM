// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只把内容层的结果交给历史写入端。显示层取得的是独立副本。
use crate::plan::Binding;
use crate::runtime::Turn;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageId {
    pub thread: String,
    pub turn: String,
    pub item: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attribution {
    pub mod_id: String,
    pub layer: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Revision {
    pub kind: String,
    pub original: String,
    pub text: String,
    pub changes: Vec<Attribution>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    text: Option<String>,
}

impl Revision {
    pub fn new(kind: &str, text: &str) -> Self {
        Self {
            kind: kind.into(),
            original: text.into(),
            text: text.into(),
            changes: vec![],
        }
    }
    pub fn label(&self) -> String {
        self.changes
            .iter()
            .map(|a| format!("{} · {}", a.layer, a.mod_id))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(super) async fn apply(
        &mut self,
        turn: &Turn,
        id: &MessageId,
        point: &str,
        resource: &str,
        tool: Option<&str>,
    ) -> Result<(), String> {
        #[cfg(feature = "shared-host")]
        if turn.rewrite_shared(self, id, point, resource, tool).await? {
            return Ok(());
        }
        self.apply_local(turn, id, point, resource, tool).await
    }

    pub(crate) async fn apply_local(
        &mut self,
        turn: &Turn,
        id: &MessageId,
        point: &str,
        resource: &str,
        tool: Option<&str>,
    ) -> Result<(), String> {
        for binding in turn.extensions().at(point, resource) {
            let msg = self.message(binding, id, tool);
            self.update(binding, turn.invoke(binding, msg).await?);
        }
        Ok(())
    }

    fn message(&self, b: &Binding, id: &MessageId, tool: Option<&str>) -> serde_json::Value {
        json!({"phase":"final","point":b.point,"resource":b.resource(),"id":id,
            "kind":self.kind,"tool":tool,"text":self.text})
    }

    fn update(&mut self, b: &Binding, patch: Patch) {
        if let Some(next) = patch.text
            && next != self.text
        {
            self.changes.push(Attribution {
                mod_id: b.owner.clone(),
                layer: b.point.into(),
            });
            self.text = next;
        }
    }

    #[cfg(feature = "mod-host-prototype")]
    pub fn input_message(&self, b: &Binding, id: &MessageId) -> Vec<u8> {
        self.message(b, id, None).to_string().into_bytes()
    }

    #[cfg(feature = "mod-host-prototype")]
    pub fn apply_reply(&mut self, b: &Binding, data: &[u8]) -> serde_json::Result<()> {
        self.update(b, serde_json::from_slice(data)?);
        Ok(())
    }
}

impl Turn {
    pub async fn rewrite_content(
        &self,
        id: &MessageId,
        kind: &str,
        text: &str,
        tool: Option<&str>,
    ) -> Result<Revision, String> {
        let mut value = if kind == "user" {
            self.submit_input(id, text).await?
        } else {
            Revision::new(kind, text)
        };
        value.apply(self, id, "content.rewrite", kind, tool).await?;
        Ok(value)
    }
}
