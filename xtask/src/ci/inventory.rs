// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::collections::BTreeSet;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    pending: Vec<String>,
    partial: Vec<String>,
    migrated: Vec<String>,
    removed_abi: Vec<String>,
    inapplicable: Vec<String>,
}

fn frozen() -> Inventory {
    serde_json::from_str(include_str!("fixtures/case-inventory.json")).unwrap()
}

fn audit(cases: &Inventory) -> Result<(), String> {
    // 按原登记顺序分组固定摘要，避免等量调换两个 ID 后误判为合法退役。
    let groups = [
        (
            "removed_abi",
            &cases.removed_abi,
            20,
            "a50cefc05a0cb486af3337286d029be983beaa678c3952828498c7721b2dd57e",
        ),
        (
            "inapplicable",
            &cases.inapplicable,
            4,
            "760462c31261e1414c0edc4cc12f8f3c76771fe7159eb1b2f486dd4dc4fa8a9a",
        ),
        (
            "partial",
            &cases.partial,
            8,
            "ddf6b40574580ce12f187e0c516b60ce884a304bc6f8ac3499e32740acda832f",
        ),
        (
            "pending",
            &cases.pending,
            238,
            "bf1f9f4b872bc731d3f64ed130ab5ce184930aa197edb28d9fe50b8bbb1aa8ef",
        ),
        (
            "migrated",
            &cases.migrated,
            141,
            "9f81ebabbe56a1fb9c4ce0404e4703b93ca21b5617252653ffe9f48bbd1bec99",
        ),
    ];
    let mut seen = BTreeSet::new();
    for (_, ids, _, _) in groups {
        for id in ids {
            if id.is_empty() || id.contains('\n') {
                return Err(format!("无效 ID {id:?}"));
            }
            if !seen.insert(id) {
                return Err(format!("重名 ID {id}"));
            }
        }
    }
    if seen.len() != 411 {
        return Err(format!("冻结 ID 应有 411 个，实际 {}", seen.len()));
    }
    for (status, ids, count, digest) in groups {
        if ids.len() != count || super::fingerprint::sha(ids.join("\n").as_bytes()) != digest {
            return Err(format!("冻结分组变化 {status}"));
        }
    }
    Ok(())
}

#[test]
fn preserves_all_frozen_ids_and_dispositions() {
    audit(&frozen()).unwrap();
}

#[test]
fn rejects_missing_id() {
    let mut cases = frozen();
    cases.partial.remove(0);
    assert_eq!(audit(&cases).unwrap_err(), "冻结 ID 应有 411 个，实际 410");
}

#[test]
fn rejects_wrong_retirement_even_when_counts_match() {
    let mut cases = frozen();
    std::mem::swap(&mut cases.pending[0], &mut cases.removed_abi[0]);
    assert_eq!(audit(&cases).unwrap_err(), "冻结分组变化 removed_abi");
}

#[test]
fn rejects_duplicate_id_across_groups() {
    let mut cases = frozen();
    cases.pending[0] = cases.partial[0].clone();
    assert_eq!(audit(&cases).unwrap_err(), "重名 ID p04-states");
}
