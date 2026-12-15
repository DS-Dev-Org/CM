// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;

#[test]
fn input_drift_preserves_old_lock_and_removes_temporary_file() {
    crate::host::bind_fixture();
    let parent = cm_test_support::TempHome::new().unwrap();
    let home = parent.path().join("lock-drift");
    #[cfg(not(windows))]
    std::fs::create_dir(&home).unwrap();
    #[cfg(windows)]
    crate::profile::Directory::create_home(&home).unwrap();
    let selected = home.join("cm-runtime.toml");
    std::fs::write(&selected, "format_version = 2\nenabled = []\n").unwrap();
    let prepared = crate::runtime_plan::prepare(&home).unwrap();
    write(&home, &prepared).unwrap();
    let original = std::fs::read(home.join("mod.lock")).unwrap();
    check(&home, prepared.plan()).unwrap();
    std::fs::write(&selected, "format_version = 2\nenabled = []\n# drift\n").unwrap();
    assert!(write(&home, &prepared).is_err());
    assert_eq!(std::fs::read(home.join("mod.lock")).unwrap(), original);
    assert!(std::fs::read_dir(&home).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")
    }));
    std::fs::remove_file(home.join("mod.lock")).unwrap();
    std::fs::remove_file(selected).unwrap();
    std::fs::remove_dir(home).unwrap();
}
