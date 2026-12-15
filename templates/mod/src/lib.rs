// SPDX-License-Identifier: MIT

use codex_modloader::prelude::*;

#[derive(Deserialize, JsonSchema)]
#[serde(crate = "codex_modloader::serde", deny_unknown_fields)]
struct GreetArgs {
    name: String,
}

/// Say hello to someone.
#[codex_modloader::tool]
fn greet(_cx: &Context, args: GreetArgs) -> Result<String> {
    Ok(format!("hello, {}", args.name))
}

codex_modloader::export_mod!(tools = [greet]);

#[cfg(test)]
mod tests {
    use super::*;
    use codex_modloader::testing::MockHost;

    #[test]
    fn greets() {
        let host = MockHost::new();
        assert_eq!(
            host.call_tool("greet", json!({"name": "cm"})).unwrap(),
            json!("hello, cm")
        );
    }
}
