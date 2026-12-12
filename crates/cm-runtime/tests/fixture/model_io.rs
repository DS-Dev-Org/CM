// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use crate::fixture::Package;
use std::fs;

pub fn export_io(p: &Package) {
    if let Some(root) = std::env::var_os("CM_HOST_FIXTURES_DIR") {
        let dir = std::path::PathBuf::from(root).join("model-io");
        fs::create_dir_all(&dir).unwrap();
        for file in fs::read_dir(p.home.join("mods")).unwrap() {
            let file = file.unwrap();
            fs::copy(file.path(), dir.join(file.file_name())).unwrap();
        }
    }
}
