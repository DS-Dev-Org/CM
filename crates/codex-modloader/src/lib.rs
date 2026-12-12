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
