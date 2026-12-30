// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! C 方案的独立可执行程序，直接编入与测试动态库相同的处理器。
#[path = "../../../../benchmarks/native/pipe.rs"]
mod pipe;
#[path = "../src/translation.rs"]
mod translation;
use codex_modloader::{json, serde_json};

fn main() {
    let roles: Vec<(String, String)> =
        serde_json::from_str(&std::env::args().nth(1).unwrap()).unwrap();
    let [(owner, role)] = roles.as_slice() else {
        panic!("one mod per program")
    };
    pipe::serve(|text| {
        assert_ne!(role, "tool-result");
        let data = json!({"phase":"final","point":"input.submit","resource":"input.submit",
            "id":{"thread":"","turn":"","item":""},"kind":"user","tool":null,"text":text});
        let patch = translation::handle(role.as_bytes(), data.to_string().as_bytes()).unwrap();
        json!([patch["text"], [owner]]).to_string()
    });
}
