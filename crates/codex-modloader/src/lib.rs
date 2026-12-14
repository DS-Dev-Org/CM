//! CM 的 mod 作者 SDK。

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
