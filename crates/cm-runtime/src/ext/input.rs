// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 输入框动作只产生新草稿。正式提交与内容改写共享归属记录。
use super::content::{MessageId, Revision};
use crate::runtime::Turn;

pub(crate) fn valid_key(key: &str) -> bool {
    if key == "ctrl+]" {
        return false;
    }
    let Some((prefix, letter)) = key.rsplit_once('+') else {
        return false;
    };
    matches!(
        prefix,
        "ctrl" | "alt" | "ctrl+alt" | "alt+shift" | "ctrl+shift" | "ctrl+alt+shift"
    ) && matches!(letter.as_bytes(), [b'a'..=b'z' | b'0'..=b'9'])
}

impl Turn {
    pub async fn edit_input(&self, key: &str, text: &str) -> Result<Revision, String> {
        let mut value = Revision::new("draft", text);
        value
            .apply(self, &MessageId::default(), "input.edit", key, None)
            .await?;
        Ok(value)
    }

    pub async fn submit_input(&self, id: &MessageId, text: &str) -> Result<Revision, String> {
        let mut value = Revision::new("user", text);
        value
            .apply(self, id, "input.submit", "input.submit", None)
            .await?;
        Ok(value)
    }
}
