// SPDX-License-Identifier: Apache-2.0

//! CM 的 mod 作者 SDK。

mod canvas;
mod host;
pub use canvas::CanvasEvent;
#[cfg(feature = "testing")]
pub mod testing;
mod fs {
    pub(crate) mod sys;
}
pub use abi::Status;
pub use host::{Context, Event};
#[doc(hidden)]
pub use host::{Handler, enter};
/// 编译期生成的 JSON Schema 以及对应的 postcard 字符串。
pub trait JsonSchema {
    const JSON: &'static str;
    #[doc(hidden)]
    const RECORD: &'static [u8];
}

pub use codex_modloader_macros::*;
pub use serde;
pub use serde_json;
pub type Result<T> = std::result::Result<T, Status>;

pub mod prelude {
    pub use crate::{Context, Event, JsonSchema, Result, Status, Value, json};
    pub use serde::{Deserialize, Serialize};
}

/// 每个扩展点有独立的处理器约定。宏负责从请求解码 Input 和序列化返回值。
pub mod ext {
    use super::*;
    macro_rules! points {
        ($($name:ident),*) => {$(
            pub trait $name {
                type Input: serde::de::DeserializeOwned + Send;
                fn call(cx: &Context, input: Self::Input) -> impl Future<Output = Result<Value>> + Send;
            }
        )*};
    }
    points!(
        StatusbarRight,
        StatusbarReplace,
        KeyBinding,
        CliCommand,
        TuiCommand,
        CommandHide,
        CommandAlias,
        CommandRename,
        CommandBefore,
        CommandAfter,
        CommandReplace,
        Tool,
        ToolDisable,
        ToolAround,
        ToolReplacement,
        ToolSchedule,
        SandboxMode,
        ApprovalMode,
        AutoApprove,
        ModuleDisable,
        Service,
        Lifecycle,
        ContextSection,
        InputRewrite,
        InputEdit,
        ModelRequest,
        ContentRewrite,
        DisplayRewrite,
        ResponseStream,
        OutputLimit
    );
}

pub use cm_abi as abi;
pub use cm_abi::{MAX_CONTRIBUTION_NAME_BYTES, MAX_RESOURCE_BYTES};

pub use serde_json::{Value, from_slice, json};

/// 构造 cm/register 数组的一项。与 mod.toml 使用同一份模型可见元数据。
pub struct Tool<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub parameters: Value,
    pub output_schema: Option<Value>,
}

impl Tool<'_> {
    pub fn registration(self) -> Value {
        let mut value = json!({"id":self.id,"kind":"tool","capability":"runtime.tool.v1",
            "resource":self.name,"description":self.description,"parameters":self.parameters});
        if let Some(output) = self.output_schema {
            value["output_schema"] = output;
        }
        value
    }
}

/// 在入口内构造数组字节，交给 HostApi.request 时须保持缓冲区存活。
pub fn registration(items: impl IntoIterator<Item = Value>) -> Vec<u8> {
    Value::Array(items.into_iter().collect())
        .to_string()
        .into_bytes()
}

/// 所有导出的入口都在动态库这一侧捕获 panic，绝不让展开跨越 C ABI。
/// # Safety
/// `host` 必须是在该实例生存期内有效的 HostApi 指针。
pub unsafe fn guard_entry(host: *const abi::HostApi, body: impl FnOnce() -> u32) -> u32 {
    catch(body).unwrap_or_else(|| {
        unsafe { report(host, 0) };
        abi::Status::Failed as u32
    })
}

/// dispatch、on_load 与 on_unload 共用同一保护层，包括取消和后台完成回调。
/// # Safety
/// `host` 与 `request` 都必须是 Host 为本次调用提供的有效指针。
pub unsafe fn guard_callback(
    host: *const abi::HostApi,
    request: *const abi::Request,
    body: impl FnOnce(),
) {
    if catch(body).is_none() {
        unsafe { report(host, (*request).handle) }
    }
}

fn catch<T>(body: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => Some(value),
        Err(payload) => {
            // 自定义 panic 载荷的析构本身也可能 panic。
            std::mem::forget(payload);
            None
        }
    }
}

unsafe fn report(host: *const abi::HostApi, handle: u64) {
    let host = unsafe { &*host };
    if let Some(complete) = host.complete {
        let data = abi::PANIC_REPORT;
        unsafe {
            complete(
                host.context,
                handle,
                abi::Status::Failed as u32,
                abi::Bytes {
                    data: data.as_ptr(),
                    len: data.len(),
                },
            )
        }
    }
}
