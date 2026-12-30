// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::path::{Path, PathBuf};

pub fn install(home: &Path, id: &str) -> PathBuf {
    use std::fs;

    let temp = cm_test_support::TempHome::new().unwrap();
    let dir = temp.path().join("source");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("mod.toml"),
        format!(
            r##"format_version=4
id="{id}"
kind="sdk"
version="1.0.0"
cm_api="^1.0"
[compat]
abi_major=1
abi_minor_min=0
abi_minor_max=0
host_api_min="0.0.0"
required_capabilities=["ui.theme"]
[provenance]
repository="https://example.org/test"
revision="0000000000000000000000000000000000000000"
license="MIT"
release_notes="theme"
[[contributions]]
kind="theme"
id="colors"
capability="ui.theme"
resource="ui.theme"
[contributions.styles."diff.added"]
fg="#123456"
"##
        ),
    )
    .unwrap();
    let (name, data) = cm_runtime::pack_cmod(&dir).unwrap();
    let path = home.join("mods").join(name);
    fs::write(&path, data).unwrap();
    path
}
