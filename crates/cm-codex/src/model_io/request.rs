// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 同一采样步骤重连时沿用请求。轮次和步骤的生命周期由上游 ExtensionData 管理。
use crate::commands::hub;
use cm_cli::runtime::ext::model_request::{ModelRequest, Sample, Samples};
use codex_extension_api::ExtensionData;
use codex_protocol::{
    config_types::ReasoningSummary,
    models::ResponseItem,
    openai_models::{ModelInfo, ReasoningEffort},
};
use serde_json::json;
use std::{borrow::Cow, path::Path};

pub struct Request<'a> {
    pub model: Cow<'a, ModelInfo>,
    pub effort: Option<ReasoningEffort>,
    pub summary: ReasoningSummary,
}

#[allow(clippy::too_many_arguments)]
pub async fn prepare<'a>(
    thread: String,
    turn: &str,
    cwd: &Path,
    turn_data: &ExtensionData,
    step: &ExtensionData,
    model: &'a ModelInfo,
    effort: Option<ReasoningEffort>,
    summary: ReasoningSummary,
    system: &mut String,
    input: &mut Vec<ResponseItem>,
) -> Result<Request<'a>, String> {
    let mut out = Request {
        model: Cow::Borrowed(model),
        effort,
        summary,
    };
    let Some(hub) = hub().filter(|h| {
        h.extensions()
            .at("model.request", "model.request")
            .next()
            .is_some()
    }) else {
        return Ok(out);
    };
    let cell = step.get_or_init(Sample::default);
    let samples = turn_data.get_or_init(Samples::default);
    let result = cell
        .prepare(&samples, async |sample| {
            let owner = hub.thread();
            let req = owner
                .turn()
                .model_request(ModelRequest {
                    thread: thread.clone(),
                    turn: turn.to_owned(),
                    sample,
                    cwd: cwd.to_string_lossy().into_owned(),
                    model: model.slug.clone(),
                    reasoning_effort: json!(out.effort).as_str().map(str::to_owned),
                    reasoning_summary: json!(summary).as_str().map(str::to_owned),
                    system: system.clone(),
                    ..Default::default()
                })
                .await?;
            if req.model != model.slug {
                let names = req
                    .changes
                    .iter()
                    .map(|a| a.mod_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                super::ui::notice(
                    &thread,
                    format!("Model {} · model.request · {}", req.model, names),
                    None,
                );
            }
            Ok(req)
        })
        .await?;
    if result.model != model.slug {
        out.model.to_mut().slug.clone_from(&result.model);
    }
    out.effort = serde_json::from_value(json!(result.reasoning_effort))
        .map_err(|e| format!("Invalid reasoning effort: {e}"))?;
    if let Some(summary) = &result.reasoning_summary {
        out.summary = serde_json::from_value(json!(summary))
            .map_err(|e| format!("Invalid reasoning summary: {e}"))?;
    }
    system.clone_from(&result.system);
    for context in &result.context {
        input.push(
            serde_json::from_value(json!({"type":"message","role":"developer",
            "content":[{"type":"input_text","text":context}]}))
            .map_err(|e| e.to_string())?,
        );
    }
    Ok(out)
}
