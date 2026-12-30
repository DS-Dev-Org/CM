// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 仅为 M1-18 Linux 对照构造 1.1 同输入的真实包。计时前完成。
#[allow(dead_code)]
#[path = "../tests/fixture/extensions.rs"]
mod extensions;
#[allow(dead_code)]
#[path = "../tests/fixture/mod.rs"]
mod fixture;

use serde_json::json;
use std::{fs, path::Path};

fn main() {
    let out = std::env::args().nth(1).unwrap();
    let base = Path::new(&out);
    let package = extensions::package();
    let native = &*fixture::NATIVE;
    assert!(native.bytes.len() + 128 * 1024 <= 256 * 1024 * 1024 / 25);
    for i in 0..50 {
        let owner = format!("bench-{i:02}");
        for role in ["tool-result", "translate", "suffix"] {
            if (role == "translate" && i != 0)
                || (role == "suffix" && ![0, 5, 9, 25, 49].contains(&i))
            {
                continue;
            }
            let (kind, resource) = if role == "tool-result" {
                ("content_rewrite", "tool_result")
            } else {
                ("input_rewrite", "input.submit")
            };
            extensions::install(
                &package,
                &owner,
                json!([{"id":role,"kind":kind,"resource":resource}]),
                "",
            );
            let mut files = fs::read_dir(package.home.join("mods")).unwrap();
            let file = files.next().unwrap().unwrap();
            assert!(files.next().is_none());
            let dst = base.join(role);
            fs::create_dir_all(&dst).unwrap();
            fs::rename(file.path(), dst.join(file.file_name())).unwrap();
        }
    }
    let empty = base.join("empty");
    cm_runtime::runtime::create_home(&empty).unwrap();
    println!(
        "{}",
        json!({"library":native.name,"sha256":native.sha256, "bytes":native.bytes.len()})
    );
}
