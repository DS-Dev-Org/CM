// SPDX-License-Identifier: MIT

use codex_modloader::prelude::*;

#[derive(Deserialize, JsonSchema)]
#[serde(crate = "codex_modloader::serde", deny_unknown_fields)]
struct Limits {
    max_samples: u32,
}

#[derive(Deserialize)]
#[serde(crate = "codex_modloader::serde")]
struct Request {
    sample: u64,
}

#[codex_modloader::model_request]
fn budget(cx: &Context, request: Request) -> Result<Value> {
    let limits: Limits = cx.config()?;
    if request.sample > u64::from(limits.max_samples) {
        Ok(json!({"cancel":"Turn budget exhausted"}))
    } else {
        Ok(json!({}))
    }
}

codex_modloader::export_mod!(handlers = [budget], config = Limits);

#[test]
fn budget_resets_for_next_turn() {
    let host = codex_modloader::testing::MockHost::with_config(json!({"max_samples":1}));
    for sample in [1, 1, 2, 1] {
        let patch = host.call("budget", json!({"sample":sample})).unwrap();
        assert_eq!(patch.get("cancel").is_some(), sample > 1);
    }
}
