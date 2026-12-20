// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 在受信任的控制器上解析每个目标。这里只登记已有入口，调用方不能传入工具或工作流。
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Kind, PLATFORMS, Platform, Result, owner, render_test};
use crate::ci::plan::candidate::{BRANCH, REPOSITORY, WORKFLOW, is_sha};
use crate::ci::{MBX_VERSION, SCCACHE_VERSION};

pub(super) fn repository_id(platform: &Platform, kind: Kind) -> Result<u64> {
    let policy: Value = serde_json::from_str(include_str!("../storage-policy.json"))?;
    let key = serde_json::to_value(kind)?;
    policy["workers"][platform.name][key.as_str().ok_or("构建方式无效")?]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or_else(|| "目标未登记物理库".into())
}

fn binding(platform: &Platform, kind: Kind) -> Result<Value> {
    let template = render_test(REPOSITORY, platform, kind)?;
    let (cache, tool) = match kind {
        Kind::Standard => (
            "sccache",
            json!({"version":SCCACHE_VERSION,"archive_sha256":platform.sccache_sha256}),
        ),
        Kind::Mbx => {
            let action = template
                .split_once("uses: jdx/mr-boxington-action@")
                .and_then(|(_, tail)| tail.split_whitespace().next())
                .filter(|sha| is_sha(sha))
                .ok_or("mbx 动作缺少固定的提交")?;
            (
                "mbx",
                json!({"version":MBX_VERSION.trim(),"action_commit":action}),
            )
        }
    };
    let digest = Sha256::digest(serde_json::to_vec(&tool)?);
    Ok(json!({
        "project":REPOSITORY, "task":"manual", "platform":platform.name,
        "environment":platform.test_environment(), "builder":"cargo", "cache":cache,
        "pipeline":kind, "tool":tool, "tool_identity_sha256":format!("{digest:x}"),
        "repository":kind.worker(owner(REPOSITORY)?, platform),
        "repository_id":repository_id(platform, kind)?, "branch":BRANCH, "path":WORKFLOW,
        "template_sha256":format!("{:x}", Sha256::digest(template)),
        "roles":["produce","accept","test"], "cache_write":false
    }))
}

pub(in crate::ci) fn manual(names: &[String], kind: Kind) -> Result<Vec<Value>> {
    names
        .iter()
        .map(|name| binding(Platform::find(name)?, kind))
        .collect()
}

pub(in crate::ci) fn inventory() -> Result<String> {
    let mut bindings = Vec::new();
    for platform in PLATFORMS {
        for kind in [Kind::Standard, Kind::Mbx] {
            bindings.push(binding(platform, kind)?);
        }
    }
    Ok(serde_json::to_string(&bindings)?)
}
