// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use crate::fixture::{self, Package, WAIT};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;

pub fn run(name: &str, test: impl Future<Output = ()>) {
    if std::env::var_os("CM_TEST_NATIVE_CHILD").is_none() {
        assert!(fixture::clean_child(&["--exact", name, "--nocapture"]).success());
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async { tokio::time::timeout(WAIT * 15, test).await.unwrap() });
}

#[allow(dead_code)] // 仅供设置测试与 Host 夹具生成使用。
pub fn management() -> Package {
    let p = package();
    // 设置用例要继续修改这份私有清单，并检查打包前的拒绝。
    install_in(
        &p,
        &p.home.parent().unwrap().join("source"),
        "translate",
        serde_json::json!([
            {"id":"settings","kind":"tool","resource":"greet","description":"Show fixture settings status.",
             "parameters":{"type":"object","properties":{},"additionalProperties":false}},
            {"id":"show-settings","kind":"cli_command","resource":"showsettings","description":"Show fixture configuration"}
        ]),
        r#"
[settings.target_lang]
type = "string"
description = "Target language"
default = "fr"
[settings.attempts]
type = "integer"
description = "Attempt limit"
default = 3
[settings.api_key]
type = "string"
description = "Translation API key"
secret = true
"#,
    );
    p
}

pub fn package() -> Package {
    let p = fixture::fixture("normal", false);
    fs::remove_file(&p.archive).unwrap();
    p
}

pub fn install(p: &Package, id: &str, entries: Value, extra: &str) {
    let copy = fixture::Timing::start("copy");
    let temp = cm_test_support::TempHome::new().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    let base = &*fixture::NATIVE;
    fs::write(source.join(&base.name), &base.bytes).unwrap();
    drop(copy);
    install_in(p, &source, id, entries, extra);
}

fn install_in(p: &Package, source: &std::path::Path, id: &str, mut entries: Value, extra: &str) {
    let generate = fixture::Timing::start("generate");
    let file = p.home.parent().unwrap().join("source/mod.toml");
    let mut m: toml::Table = toml::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    let mut caps = std::collections::BTreeSet::new();
    for entry in entries.as_array_mut().unwrap() {
        let kind = serde_json::from_value(entry["kind"].clone()).unwrap();
        let point = cm_runtime::ext::point(&kind);
        entry["capability"] = point.capability.into();
        caps.insert(point.capability);
    }
    let data = serde_json::to_vec(&entries).unwrap();
    m.insert("id".into(), id.into());
    m.remove("dependencies");
    m.remove("conflicts");
    m.extend(toml::from_str::<toml::Table>(extra).unwrap());
    m["compat"]["required_capabilities"] = toml::Value::try_from(caps).unwrap();
    m["contributions"] = toml::Value::try_from(entries).unwrap();
    let resource = &mut m["resources"].as_array_mut().unwrap()[0];
    resource["size"] = (data.len() as i64).into();
    resource["sha256"] = format!("{:x}", Sha256::digest(&data)).into();
    fs::write(source.join("mode.txt"), data).unwrap();
    fs::write(source.join("mod.toml"), toml::to_string(&m).unwrap()).unwrap();
    drop(generate);
    let _archive = fixture::Timing::start("archive");
    let (name, bytes) = cm_runtime::pack_cmod(source).unwrap();
    fs::write(p.home.join("mods").join(name), bytes).unwrap();
}
