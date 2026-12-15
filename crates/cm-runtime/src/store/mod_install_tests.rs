// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;

#[test]
fn stages_and_syncs_mod_files_with_native_directory_handles() {
    let parent = cm_test_support::TempHome::new().unwrap();
    let path = parent.path().join("install");
    let directory = Directory::create_home(&path).unwrap();
    let stage = directory.staging("pending").unwrap();
    let files = BTreeMap::from([
        ("mod.toml".into(), b"test manifest".to_vec()),
        ("resources/example.txt".into(), b"test resource".to_vec()),
    ]);
    write_staged_package(&stage, &files).unwrap();
    assert_eq!(
        std::fs::read(stage.path.join("mod.toml")).unwrap(),
        b"test manifest"
    );
    assert_eq!(
        std::fs::read(stage.path.join("resources").join("example.txt")).unwrap(),
        b"test resource"
    );
    drop(stage);
    drop(directory);
    std::fs::remove_dir_all(path).unwrap();
}
