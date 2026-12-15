// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::{
    io,
    path::{Path, PathBuf},
};

/// Windows 的 TEMP 可能使用 8.3 短名称。原生校验器要求完整盘符路径。
pub fn directory(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    #[cfg(windows)]
    if let Some(raw) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        if !Path::new(raw).is_absolute() {
            return Err(io::Error::other("expected an absolute drive path"));
        }
        return Ok(raw.into());
    }
    Ok(path)
}

#[test]
fn directory_is_absolute_and_accepted_by_native_checks() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = directory(&scratch.path().join(".")).unwrap();
    assert!(dir.is_absolute());
    std::fs::write(dir.join("item"), b"test").unwrap();
    assert_eq!(cm_runtime::author::resource(&dir, "item").unwrap(), b"test");
}
