// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::path::Path;

const RULES: &[(&str, &str, &str)] = &[
    (
        "include_str!(env!(",
        "Host 身份由调用方在运行时注入",
        "m0-02",
    ),
    ("CM_NATIVE_TRACE", "使用正式的诊断或跟踪接口", "m0-02"),
    ("advanced_hook", "旧钩子已退出支持范围", "m0-02"),
    ("base.base", "ABI 表使用带 struct_size 的平铺结构", "m1-01"),
    ("/proc/self/fd", "目录枚举必须使用已打开的目录句柄", "m1-02"),
];

pub(super) fn check(file: &Path, contents: &str, issues: &mut Vec<String>) {
    for (index, line) in contents.lines().enumerate() {
        for &(pattern, reason, change) in RULES {
            if line.contains(pattern)
                && !(pattern == "/proc/self/fd"
                    && file == Path::new("crates/cm-runtime/src/loader/dl/linux.rs"))
            {
                issues.push(format!(
                    "{}:{}: {pattern} 从 {change} 起禁用。{reason}",
                    file.display(),
                    index + 1
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_file_line_and_reason() {
        let mut issues = Vec::new();
        check(Path::new("test.rs"), "\nCM_NATIVE_TRACE\n", &mut issues);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].starts_with("test.rs:2:"));
        assert!(issues[0].contains("使用正式的诊断或跟踪接口"));
    }

    #[test]
    fn only_linux_loader_may_use_the_memfd_path() {
        let mut issues = Vec::new();
        check(
            Path::new("crates/cm-runtime/src/loader/dl/linux.rs"),
            "/proc/self/fd/7",
            &mut issues,
        );
        assert!(issues.is_empty());
        check(
            Path::new("crates/cm-runtime/src/fs/sys/linux.rs"),
            "/proc/self/fd/7",
            &mut issues,
        );
        assert_eq!(issues.len(), 1);
    }
}
