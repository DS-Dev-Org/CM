// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 一次逻辑采样生成一份请求快照。重试复用快照，新一轮独立计数。
use super::content::Attribution;
use crate::runtime::Turn;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub struct Samples(AtomicU64);
/// 单个采样步骤的缓存。即使初始化任务被取消，重入也沿用原编号。
#[derive(Default)]
pub struct Sample {
    number: std::sync::OnceLock<u64>,
    result: tokio::sync::OnceCell<Result<ModelRequest, String>>,
}

impl Sample {
    pub async fn prepare(
        &self,
        turn: &Samples,
        wrap: impl AsyncFnOnce(u64) -> Result<ModelRequest, String>,
    ) -> Result<&ModelRequest, String> {
        self.result
            .get_or_init(|| {
                let number = *self
                    .number
                    .get_or_init(|| turn.0.fetch_add(1, Ordering::Relaxed) + 1);
                wrap(number)
            })
            .await
            .as_ref()
            .map_err(Clone::clone)
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ModelRequest {
    pub thread: String,
    pub turn: String,
    pub sample: u64,
    pub cwd: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub reasoning_summary: Option<String>,
    pub system: String,
    pub context: Vec<String>,
    pub changes: Vec<Attribution>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct Patch {
    model: Option<String>,
    reasoning_effort: Option<String>,
    reasoning_summary: Option<String>,
    system: Option<String>,
    context: Vec<String>,
    cancel: Option<String>,
}
impl Turn {
    pub async fn model_request(&self, mut request: ModelRequest) -> Result<ModelRequest, String> {
        for b in self.extensions().at("model.request", "model.request") {
            let patch: Patch = self.invoke(b, json!(&request)).await?;
            if let Some(reason) = patch.cancel {
                return Err(format!(
                    "Model request cancelled by {}: {}",
                    b.owner, reason
                ));
            }
            let mut changed = false;
            if let Some(model) = patch.model {
                if model.trim().is_empty() || model.chars().any(char::is_control) {
                    return Err(format!("{}: invalid model", b.owner));
                }
                if request.model != model {
                    request.model = model;
                    changed = true;
                }
            }
            if let Some(effort) = patch.reasoning_effort
                && request.reasoning_effort.as_ref() != Some(&effort)
            {
                request.reasoning_effort = Some(effort);
                changed = true;
            }
            if let Some(summary) = patch.reasoning_summary
                && request.reasoning_summary.as_ref() != Some(&summary)
            {
                request.reasoning_summary = Some(summary);
                changed = true;
            }
            if let Some(system) = patch.system.filter(|s| !s.is_empty()) {
                if !request.system.is_empty() {
                    request.system.push_str("\n\n");
                }
                request.system.push_str(&system);
                changed = true;
            }
            if !patch.context.is_empty() {
                request.context.extend(patch.context);
                changed = true;
            }
            if changed {
                request.changes.push(Attribution {
                    mod_id: b.owner.clone(),
                    layer: b.point.to_owned(),
                });
            }
        }
        Ok(request)
    }
}
