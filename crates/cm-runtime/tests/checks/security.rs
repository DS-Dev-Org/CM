// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;

#[test]
fn registration_and_abi_failures_never_enable_a_mod() {
    if !child("security::registration_and_abi_failures_never_enable_a_mod") {
        return;
    }
    run(async {
        for (mode, rule) in [
            ("wrong-abi", "^99.0"),
            ("init-fail", "status"),
            ("future-minor", "unsupported ABI"),
            ("short", "struct_size"),
            ("null-table", "null or misaligned"),
            ("duplicate-id", "duplicate"),
            ("foreign", "unexpected"),
            ("reserved", "unexpected"),
            ("load-error", "on_load"),
            ("null-dispatch", "missing dispatch"),
            ("missing", "missing"),
            ("extra", "example__other"),
            ("invalid", "invalid"),
        ] {
            let package = fixture(mode, false);
            let error = load(&package)
                .await
                .err()
                .expect("fixture must be rejected");
            assert!(error.message.contains(rule), "{mode}: {}", error.message);
            assert_eq!(error.already_native_executed, mode != "wrong-abi");
            if mode == "wrong-abi" {
                assert!(error.to_string().contains("mods/example-1.0.0"));
                assert!(error.json()["message"].as_str().unwrap().contains("^99.0"));
                assert!(
                    !error
                        .json()
                        .to_string()
                        .contains(package.home.to_str().unwrap())
                );
            }
        }
    });
}
