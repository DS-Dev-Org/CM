// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Codex 的执行器、调度和模型请求适配。保持上游原始输出对象直到 mod 明确替换结果。
use crate::commands::{enabled, hub};
use cm_cli::runtime::{
    plan::{Binding, Extensions},
    runtime::Hub,
};
use codex_tools::{
    FunctionCallError, JsonToolOutput, ResponsesApiNamespaceTool, ResponsesApiTool, ToolCall,
    ToolExecutor, ToolExecutorFuture, ToolName, ToolOutput, ToolPayload, ToolSpec,
};
use serde_json::{Value, json, value::RawValue};
use std::sync::Arc;

fn spec(b: &Binding) -> Result<ResponsesApiTool, String> {
    let c = &b.contribution;
    Ok(ResponsesApiTool {
        name: c.resource.clone(),
        description: c.description.clone().ok_or("missing tool description")?,
        strict: false,
        defer_loading: None,
        parameters: serde_json::from_value(c.parameters.clone().ok_or("missing parameters")?)
            .map_err(|e| format!("{} {}: {e}", b.owner, b.resource()))?,
        output_schema: c.output_schema.clone().map(Into::into),
    })
}

pub(crate) fn validate(ext: &Extensions) -> Result<(), String> {
    for b in &ext.bindings {
        if b.point == "tool.add" {
            spec(b)?;
        }
    }
    Ok(())
}

struct Tool(&'static Hub, Binding, ResponsesApiTool);
impl ToolExecutor for Tool {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(self.1.resource())
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::Function(self.2.clone())
    }
    fn handle<'a>(&'a self, call: ToolCall<'a>) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            let result = self
                .0
                .add_tool(&self.1, arguments(&call.payload))
                .await
                .map_err(FunctionCallError::RespondToModel)?;
            Ok(Box::new(JsonToolOutput::new(result)) as Box<dyn ToolOutput>)
        })
    }
}

pub(crate) fn contributed() -> Vec<Arc<dyn ToolExecutor>> {
    let Some(hub) = hub() else { return vec![] };
    hub.extensions()
        .bindings
        .iter()
        .filter(|b| {
            b.active && b.point == "tool.add" && enabled(&format!("tools.{}", b.resource()))
        })
        .map(|b| {
            Arc::new(Tool(hub, b.clone(), spec(b).expect("validated tool")))
                as Arc<dyn ToolExecutor>
        })
        .collect()
}

fn arguments(payload: &ToolPayload) -> Value {
    match payload {
        ToolPayload::Function { arguments } => {
            serde_json::from_str(arguments).unwrap_or_else(|_| json!(arguments))
        }
        ToolPayload::Custom { input } => json!(input),
        ToolPayload::ToolSearch { arguments } => json!(arguments),
    }
}
fn rewrite(payload: ToolPayload, args: Value) -> Result<ToolPayload, FunctionCallError> {
    Ok(match payload {
        ToolPayload::Function { .. } => ToolPayload::Function {
            arguments: args.to_string(),
        },
        ToolPayload::Custom { .. } => ToolPayload::Custom {
            input: args
                .as_str()
                .ok_or_else(|| {
                    FunctionCallError::RespondToModel("expected text for a custom tool".into())
                })?
                .to_owned(),
        },
        ToolPayload::ToolSearch { .. } => ToolPayload::ToolSearch {
            arguments: serde_json::from_value(args)
                .map_err(|e| FunctionCallError::RespondToModel(e.to_string()))?,
        },
    })
}

/// web.run 是 Codex 自带的客户端搜索执行器，统一使用公开资源名 web_search。
fn resource(name: &ToolName) -> Option<&str> {
    match name.namespace.as_deref() {
        Some("web") if name.name == "run" => Some("web_search"),
        Some(
            "multi_agent_v1" | "collaboration" | "clock" | "goals" | "history" | "memories"
            | "notes" | "guardian_board" | "guardian" | "skills" | "image_gen" | "image_generation",
        ) => Some(&name.name),
        _ if name.is_default_namespace() => Some(&name.name),
        _ => None,
    }
}

pub fn standalone_search() -> bool {
    hub().is_some_and(|h| {
        let ext = h.extensions();
        enabled("tools.web_search")
            && ext.at("tool.wrap", "web_search").next().is_some()
            && ext.at("tool.replace", "web_search").next().is_none()
    })
}

pub fn check_search(specs: &[ToolSpec]) -> Result<(), String> {
    if standalone_search()
        && specs
            .iter()
            .any(|s| matches!(s, ToolSpec::WebSearch { .. }))
    {
        return Err("This provider only exposes hosted web_search. Wrapping requires standalone web search or a local tool.replace provider.".into());
    }
    Ok(())
}

pub fn disabled(names: impl Iterator<Item = ToolName>) -> Vec<ToolName> {
    let Some(h) = hub() else { return vec![] };
    let ext = h.extensions();
    if ext.disabled.is_empty() {
        return vec![];
    }
    names
        .filter(|n| {
            resource(n).is_some_and(|key| ext.disabled.contains_key(&format!("tools.{key}")))
        })
        .collect()
}

pub fn visible(mut specs: Vec<ToolSpec>) -> Vec<ToolSpec> {
    let Some(host) = hub() else {
        return specs;
    };
    let ext = host.extensions();
    // 模型服务只提供托管声明。仅当原工具可见且选中了本地替换者时才公布本地函数。
    if let Some(binding) = ext.at("tool.replace", "web_search").next() {
        for spec in &mut specs {
            if matches!(spec, ToolSpec::WebSearch { .. }) {
                *spec=ToolSpec::Function(ResponsesApiTool{
                    name:"web_search".into(),
                    description:binding.contribution.description.clone().unwrap_or_else(||format!("Search the web via {}.",binding.owner)),
                    parameters:serde_json::from_value(json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"]})).expect("web search parameters"),
                    strict:false,defer_loading:None,output_schema:None,
                });
            }
        }
    }
    let keep = |name: &str| enabled(&format!("tools.{name}"));
    specs.retain_mut(|s| match s {
        ToolSpec::Namespace(ns) => {
            ns.tools.retain(|t| {
                let name = match t {
                    ResponsesApiNamespaceTool::Function(t) => &t.name,
                    ResponsesApiNamespaceTool::Custom(t) => &t.name,
                };
                resource(&ToolName::namespaced(ns.name.clone(), name)).is_none_or(keep)
            });
            !ns.tools.is_empty()
        }
        _ => keep(s.name()),
    });
    specs
}

// Codex 的内部 schema 类型仅覆盖 JSON Schema 子集，向模型发送时还原声明的完整值。
pub fn metadata(mut tools: Vec<Value>) -> Vec<Value> {
    let Some(host) = hub() else { return tools };
    for tool in &mut tools {
        if tool["type"] == "namespace" && tool["name"] == "functions" {
            if let Some(children) = tool["tools"].as_array_mut() {
                *children = metadata(std::mem::take(children));
            }
            continue;
        }
        if let Some(name) = tool["name"].as_str().map(str::to_owned)
            && let Some(b) = host.extensions().at("tool.add", &name).next()
        {
            tool["parameters"] = b.contribution.parameters.clone().unwrap();
            if let Some(schema) = &b.contribution.output_schema {
                tool["output_schema"] = schema.clone()
            }
        }
    }
    tools
}
pub fn request(raw: Arc<RawValue>) -> serde_json::Result<Arc<RawValue>> {
    if !hub().is_some_and(|h| {
        h.extensions()
            .bindings
            .iter()
            .any(|b| b.active && b.point == "tool.add")
    }) {
        return Ok(raw);
    }
    let tools = metadata(serde_json::from_str(raw.get())?);
    serde_json::value::to_raw_value(&tools).map(Arc::from)
}

pub async fn parallel(name: &ToolName, default: bool) -> bool {
    let Some(h) = hub() else { return default };
    let Some(key) = resource(name) else {
        return default;
    };
    h.tool_parallel(key, default)
        .await
        .unwrap_or_else(|reason| {
            eprintln!("{reason}");
            default
        })
}

pub async fn execute<T, F: Future<Output = Result<T, FunctionCallError>>>(
    name: ToolName,
    payload: ToolPayload,
    run: impl FnOnce(ToolPayload) -> F,
    output: impl FnOnce(&T) -> Value,
    build: impl FnOnce(Box<dyn ToolOutput>) -> T,
) -> Result<T, FunctionCallError> {
    let Some(h) = hub() else {
        return run(payload).await;
    };
    let ext = h.extensions();
    let Some(key) = resource(&name) else {
        return run(payload).await;
    };
    if enabled(&format!("tools.{key}"))
        && ext.at("tool.wrap", key).next().is_none()
        && ext.at("tool.replace", key).next().is_none()
    {
        return run(payload).await;
    }
    let args = arguments(&payload);
    let call = h
        .prepare_tool(key, args.clone())
        .await
        .map_err(FunctionCallError::RespondToModel)?;
    let mut original = None;
    let mut value = Value::Null;
    if call.result.is_none() {
        let payload = if call.arguments == args {
            payload
        } else {
            rewrite(payload, call.arguments.clone())?
        };
        let result = run(payload).await?;
        if call.wrapped() {
            value = output(&result)
        }
        original = Some(result);
    }
    match call
        .finish(value)
        .await
        .map_err(FunctionCallError::RespondToModel)?
    {
        Some(value) => Ok(build(Box::new(JsonToolOutput::new(value)))),
        None => Ok(original.expect("unmodified tool output")),
    }
}
