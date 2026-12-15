// SPDX-License-Identifier: MIT

use codex_modloader::prelude::*;

#[derive(Deserialize)]
#[serde(crate = "codex_modloader::serde")]
struct Call {
    tool: String,
}

#[codex_modloader::tool_schedule]
fn schedule(_: &Context, call: Call) -> Result<Option<bool>> {
    Ok(match call.tool.as_str() {
        "exec_command" | "write_stdin" => Some(false),
        "view_image" => Some(true),
        _ => None,
    })
}
codex_modloader::export_mod!(handlers = [schedule]);

#[test]
fn overrides_and_fallback() {
    let host = codex_modloader::testing::MockHost::new();
    for (tool, expected) in [
        ("exec_command", json!(false)),
        ("view_image", json!(true)),
        ("other", Value::Null),
    ] {
        assert_eq!(
            host.call("schedule", json!({"tool":tool,"parallel":true})),
            Ok(expected)
        );
    }
}
